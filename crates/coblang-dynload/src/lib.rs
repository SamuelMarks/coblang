//! Audited POSIX `dlopen`/`dlsym` and Win32 `LoadLibraryExW`/`GetProcAddress` dynamic COBOL module loader, PTY, and process-tree sandbox.

/// Pure-safe target linker directive planner for `coblang-dynload/build.rs`.
pub mod build_directives;
/// Audited cross-platform subprocess tree isolation (`process_group` on Unix,
///
/// Win32 `JobObject` on Windows).
pub mod process_sandbox;
/// Audited in-binary and shared-library dynamic `CALL` / `CANCEL` module registry.
pub mod registry;

use std::collections::BTreeSet;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::{Mutex, OnceLock};

use coblang_common::{CoblangError, Result, TargetOsFamily};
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

impl DynloadFsProbe {
    /// Returns the default [`std::fs`] / [`mod@std::env`] probe implementation.
    #[must_use]
    pub const fn std_fs() -> Self {
        Self {
            is_file: default_probe_is_file,
            is_dir: default_probe_is_dir,
            read_dir: default_probe_read_dir,
            read_prefix4: default_probe_read_prefix4,
            current_dir: default_probe_current_dir,
        }
    }
}

/// Default [`DynloadFsProbe::is_file`] implementation backed by [`Path::is_file`].
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
fn default_probe_is_file(path: &Path) -> bool {
    path.is_file()
}

/// Default [`DynloadFsProbe::is_dir`] implementation backed by [`Path::is_dir`].
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
fn default_probe_is_dir(path: &Path) -> bool {
    path.is_dir()
}

/// Default [`DynloadFsProbe::read_dir`] implementation backed by [`std::fs::read_dir`].
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
fn default_probe_read_dir(dir: &Path) -> Option<Vec<PathBuf>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(rd.flatten().map(|e| e.path()).collect())
}

/// Default [`DynloadFsProbe::read_prefix4`] implementation backed by [`std::fs::File::open`].
///
/// # Arguments
///
/// * `path` - Candidate file path.
fn default_probe_read_prefix4(path: &Path) -> Option<[u8; 4]> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path).ok()?;
    let mut hdr = [0_u8; 4];
    f.read_exact(&mut hdr).ok()?;
    Some(hdr)
}

/// Default [`DynloadFsProbe::current_dir`] implementation backed by [`std::env::current_dir`].
fn default_probe_current_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_default()
}

/// Returns the process-wide [`DynloadFsProbe`] mutex slot.
fn dynload_fs_probe_slot() -> &'static Mutex<DynloadFsProbe> {
    /// Lazily initialized dynamic-loader filesystem probe table.
    static SLOT: OnceLock<Mutex<DynloadFsProbe>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(DynloadFsProbe::std_fs()))
}

/// Installs a custom [`DynloadFsProbe`] (or resets to [`DynloadFsProbe::std_fs`] when `None`).
///
/// # Arguments
///
/// * `probe` - Custom filesystem probe table, or `None` to restore [`DynloadFsProbe::std_fs`].
pub fn register_dynload_fs_probe(probe: Option<DynloadFsProbe>) {
    let mut guard = dynload_fs_probe_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = probe.unwrap_or_else(DynloadFsProbe::std_fs);
}

/// Snapshots the active [`DynloadFsProbe`] table.
fn active_dynload_fs_probe() -> DynloadFsProbe {
    *dynload_fs_probe_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

impl ModuleVisibilityTracker {
    /// Creates an empty [`ModuleVisibilityTracker`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            local_only: BTreeSet::new(),
            promoted_global: BTreeSet::new(),
        }
    }

    /// Records a successful dynamic library open for module base address `addr`.
    ///
    /// # Arguments
    ///
    /// * `addr` - Loaded module base provenance address (`HMODULE`).
    /// * `was_already_loaded` - `true` if `addr` was already mapped in the process prior to this open call.
    /// * `scope` - Requested [`SymbolVisibilityScope`].
    pub fn record_open(
        &mut self,
        addr: usize,
        was_already_loaded: bool,
        scope: SymbolVisibilityScope,
    ) {
        match scope {
            SymbolVisibilityScope::Global => {
                let _ignored = self.local_only.remove(&addr);
                let _ignored = self.promoted_global.insert(addr);
            }
            SymbolVisibilityScope::Local => {
                if !was_already_loaded && !self.promoted_global.contains(&addr) {
                    let _ignored = self.local_only.insert(addr);
                }
            }
        }
    }

    /// Updates visibility tracking after releasing a handle for `addr`.
    ///
    /// # Arguments
    ///
    /// * `addr` - Module base provenance address (`HMODULE`).
    /// * `still_loaded` - `true` if `addr` remains mapped in the process (non-zero OS refcount).
    pub fn record_close(&mut self, addr: usize, still_loaded: bool) {
        if !still_loaded {
            let _ignored = self.local_only.remove(&addr);
            let _ignored = self.promoted_global.remove(&addr);
        }
    }

    /// Returns `true` if `addr` participates in global [`resolve_in_current_process`] scans.
    ///
    /// # Arguments
    ///
    /// * `addr` - Candidate module base provenance address (`HMODULE`).
    #[must_use]
    pub fn is_globally_visible(&self, addr: usize) -> bool {
        !self.local_only.contains(&addr)
    }
}

#[cfg(windows)]
/// Returns the process-wide [`ModuleVisibilityTracker`] mutex on Windows.
fn windows_visibility_tracker() -> &'static Mutex<ModuleVisibilityTracker> {
    /// Process-wide Windows dynamic-module visibility tracker singleton.
    static TRACKER: OnceLock<Mutex<ModuleVisibilityTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(ModuleVisibilityTracker::new()))
}

#[cfg(windows)]
/// Enumerates all `HMODULE` handles currently mapped in the calling Windows process.
fn enumerate_process_hmodules() -> Vec<NonNull<c_void>> {
    #[expect(
        unsafe_code,
        reason = "Audited `K32EnumProcessModules` snapshot of loaded process `HMODULE` handles."
    )]
    // SAFETY: `mods` and `needed` are stack-initialized and bounds-checked (`mods[0]` is the main `.exe`).
    unsafe {
        let mut mods: [*mut c_void; 256] = [core::ptr::null_mut(); 256];
        let mut needed: u32 = 0;
        let cap_bytes = u32::try_from(size_of_val(&mods)).unwrap_or(0);
        let _ignored = win32_dl::K32EnumProcessModules(
            win32_dl::GetCurrentProcess(),
            mods.as_mut_ptr(),
            cap_bytes,
            &raw mut needed,
        );
        let count = (needed as usize / size_of::<*mut c_void>()).min(mods.len());
        mods.get(..count)
            .unwrap_or(&[])
            .iter()
            .copied()
            .filter_map(NonNull::new)
            .collect()
    }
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

/// Encodes `trimmed` with uppercase ASCII alphanumerics and `_XX_` hex escapes after `prefix`.
///
/// # Arguments
///
/// * `prefix` - Symbol namespace prefix (`__coblang_prog_`, `__coblang_thunk_`, or `__coblang_cancel_`).
/// * `trimmed` - Whitespace-trimmed logical COBOL identifier.
#[must_use]
fn encode_prefixed_cobol_symbol(prefix: &str, trimmed: &str) -> String {
    let mut out = String::from(prefix);
    for byte in trimmed.bytes() {
        let upper = byte.to_ascii_uppercase();
        if upper.is_ascii_alphanumeric() {
            out.push(char::from(upper));
        } else {
            let _ignored = write!(out, "_{byte:02X}_");
        }
    }
    out
}

/// Mangles a COBOL program or entry identifier according to `style`.
///
/// # Arguments
///
/// * `raw_name` - Unquoted COBOL `PROGRAM-ID` or `CALL` literal string.
/// * `style` - Canonical COBOL prefix, thunk, cancel hook, or plain C identifier convention.
#[must_use]
pub fn mangle_program_symbol(raw_name: &str, style: SymbolMangleStyle) -> String {
    let trimmed = raw_name.trim();
    match style {
        SymbolMangleStyle::CobolCanonical => {
            encode_prefixed_cobol_symbol("__coblang_prog_", trimmed)
        }
        SymbolMangleStyle::CobolThunk => encode_prefixed_cobol_symbol("__coblang_thunk_", trimmed),
        SymbolMangleStyle::CobolCancel => {
            encode_prefixed_cobol_symbol("__coblang_cancel_", trimmed)
        }
        SymbolMangleStyle::RawC => {
            let mut out = String::with_capacity(trimmed.len());
            for ch in trimmed.chars() {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    out.push(ch);
                } else {
                    out.push('_');
                }
            }
            out
        }
    }
}

/// Uniform C-ABI thunk signature `(argc, argv_words) -> return_word` emitted for COBOL entrypoints.
///
/// Every argument slot in `argv_words` is an explicit 64-bit word (`u64`) on both 32-bit (`wasm32`)
/// and 64-bit (`x86_64`, `aarch64`, `wasm64`) targets so 64-bit `BY VALUE` scalars and pointers
/// share an unambiguous 8-byte stride.
pub type CobolThunkFn = unsafe extern "C" fn(i32, *const u64) -> i64;

/// Host-provided dynamic module resolver callback hook for WebAssembly or embedded hosts.
pub type WasmHostModuleLoaderFn = fn(&str) -> Option<ResolvedEntrySymbol>;

/// Registers or clears an optional host-provided dynamic module resolver callback.
///
/// # Arguments
///
/// * `loader` - Optional host callback invoked when resolving external module names.
pub fn register_wasm_host_module_loader(loader: Option<WasmHostModuleLoaderFn>) {
    *wasm_host_module_loader_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = loader;
}

/// Queries any registered [`WasmHostModuleLoaderFn`] for `module_name`.
///
/// # Arguments
///
/// * `module_name` - Trimmed COBOL module identifier.
#[must_use]
pub fn query_wasm_host_module_loader(module_name: &str) -> Option<ResolvedEntrySymbol> {
    let loader = *wasm_host_module_loader_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loader.and_then(|cb| cb(module_name))
}

/// Returns the process-wide [`WasmHostModuleLoaderFn`] mutex.
fn wasm_host_module_loader_slot() -> &'static Mutex<Option<WasmHostModuleLoaderFn>> {
    /// Singleton mutex storing an optional host-supplied WebAssembly module loader callback.
    static SLOT: OnceLock<Mutex<Option<WasmHostModuleLoaderFn>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Returns `true` when `addr` is a plausible non-null function address for the target platform.
///
/// On native virtual-memory OSes (`is_wasm == false`), addresses `< 4096` reside in the unmapped
/// zero page and are rejected. On WebAssembly (`is_wasm == true`), function pointers are 1-based
/// indices into `__indirect_function_table` (`0` is null, `>= 1` is valid).
///
/// # Arguments
///
/// * `addr` - Raw integer code pointer address.
/// * `is_wasm` - `true` when targeting WebAssembly (`target_family = "wasm"`).
#[must_use]
pub const fn is_plausible_code_address(addr: usize, is_wasm: bool) -> bool {
    if is_wasm { addr >= 1 } else { addr >= 4096 }
}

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

#[expect(
    unsafe_code,
    reason = "POSIX `dlopen`/`dlclose` handles are process-wide and thread-safe to transfer across threads."
)]
// SAFETY: POSIX guarantees `dlopen` / `dlclose` operate on the process-wide dynamic loader table with internal synchronization.
unsafe impl Send for LoadedModuleHandle {}

#[expect(
    unsafe_code,
    reason = "Shared `&LoadedModuleHandle` references only perform read-only `dlsym` / `GetProcAddress` queries while `Drop` requires `&mut self`."
)]
// SAFETY: POSIX `dlsym` and Win32 `GetProcAddress` on a live handle are thread-safe read operations, and unloading requires exclusive ownership (`Drop`).
unsafe impl Sync for LoadedModuleHandle {}

impl Drop for LoadedModuleHandle {
    /// Releases the underlying dynamic library handle (`dlclose` on Unix, `FreeLibrary` on Windows).
    fn drop(&mut self) {
        #[cfg(any(unix, windows))]
        if self.owns_os_handle {
            #[cfg(unix)]
            #[expect(
                unsafe_code,
                reason = "Audited RAII release of valid non-null `dlopen` handle."
            )]
            // SAFETY: `self.raw` was returned by a successful `dlopen` call and is closed once in `Drop`.
            unsafe {
                let _ignored = dlclose(self.raw.as_ptr());
            }
            #[cfg(windows)]
            {
                let addr = self.raw.as_ptr().expose_provenance();
                #[expect(
                    unsafe_code,
                    reason = "Audited RAII `FreeLibrary` release of valid reference-counted `HMODULE`."
                )]
                // SAFETY: `self.raw` was returned by `LoadLibraryExW` or `GetModuleHandleExW` (incremented refcount) and released once here.
                unsafe {
                    let _ignored = win32_dl::FreeLibrary(self.raw.as_ptr());
                }
                let still_loaded = enumerate_process_hmodules().contains(&self.raw);
                windows_visibility_tracker()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_close(addr, still_loaded);
            }
        }
        #[cfg(target_family = "wasm")]
        {
            _ = (self.raw, self.owns_os_handle);
        }
    }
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

impl EntryProgramFlags {
    /// Default program flags (neither non-recursive `INITIAL` nor `CHAINING`).
    pub const NONE: Self = Self(0);
    /// Target is a non-recursive `IS INITIAL` COBOL program (`EC-PROGRAM-RECURSIVE-CALL`).
    pub const NONREC_INITIAL: Self = Self(1);
    /// Target declares `PROCEDURE DIVISION CHAINING` (cannot be invoked via `CALL`).
    pub const CHAINING: Self = Self(2);

    /// Decodes the low two ABI registration flag bits (`bit 0 = NONREC_INITIAL`, `bit 1 = CHAINING`).
    ///
    /// # Arguments
    ///
    /// * `flags_bits` - Raw TU registration flag byte.
    #[must_use]
    pub const fn from_abi_bits(flags_bits: u8) -> Self {
        Self(flags_bits & 0x03)
    }

    /// Conditionally sets [`Self::NONREC_INITIAL`] when `present` is `true`.
    ///
    /// # Arguments
    ///
    /// * `present` - Whether the `__coblang_nonrec_init_*` marker symbol is present.
    #[must_use]
    pub const fn with_nonrec_initial_if(self, present: bool) -> Self {
        if present { Self(self.0 | 1) } else { self }
    }

    /// Conditionally sets [`Self::CHAINING`] when `present` is `true`.
    ///
    /// # Arguments
    ///
    /// * `present` - Whether the `__coblang_chaining_*` marker symbol is present.
    #[must_use]
    pub const fn with_chaining_if(self, present: bool) -> Self {
        if present { Self(self.0 | 2) } else { self }
    }

    /// Returns `true` when [`Self::NONREC_INITIAL`] is set.
    #[must_use]
    pub const fn is_nonrec_initial(self) -> bool {
        (self.0 & 1) != 0
    }

    /// Returns `true` when [`Self::CHAINING`] is set.
    #[must_use]
    pub const fn has_chaining(self) -> bool {
        (self.0 & 2) != 0
    }
}

impl ResolvedEntrySymbol {
    /// Wraps a zero-argument `extern "C" fn() -> i32` function pointer.
    ///
    /// # Arguments
    ///
    /// * `func` - Direct C-ABI entrypoint function.
    #[must_use]
    pub const fn from_fn(func: extern "C" fn() -> i32) -> Self {
        Self {
            func,
            thunk: None,
            cancel_hook: None,
            c_alias_ptr: None,
            kind: ResolvedTargetKind::CompanionC,
            is_nonrec_initial: false,
            has_chaining: false,
        }
    }

    /// Wraps a COBOL entrypoint together with its uniform [`CobolThunkFn`] and optional [`CancelResetFn`].
    ///
    /// # Arguments
    ///
    /// * `func` - Direct C-ABI entrypoint function.
    /// * `thunk` - Uniform `(argc, argv)` dispatcher thunk.
    /// * `cancel_hook` - Optional `CANCEL` state-reset callback.
    #[must_use]
    pub const fn from_thunk(
        func: extern "C" fn() -> i32,
        thunk: CobolThunkFn,
        cancel_hook: Option<CancelResetFn>,
    ) -> Self {
        Self {
            func,
            thunk: Some(thunk),
            cancel_hook,
            c_alias_ptr: None,
            kind: ResolvedTargetKind::CobolProgram,
            is_nonrec_initial: false,
            has_chaining: false,
        }
    }

    /// Wraps an in-binary compiled COBOL entrypoint (`__coblang_prog_*`) with optional C alias
    /// wrapper address and `CANCEL` reset hook.
    ///
    /// # Arguments
    ///
    /// * `func` - Zero-argument COBOL entrypoint reading `ActiveModuleFrame`.
    /// * `c_alias_ptr` - Optional C-ABI wrapper address (`0` when absent).
    /// * `cancel_hook` - Optional `CANCEL` state-reset callback.
    #[must_use]
    pub const fn from_cobol_in_binary(
        func: extern "C" fn() -> i32,
        c_alias_ptr: Option<usize>,
        cancel_hook: Option<CancelResetFn>,
    ) -> Self {
        Self {
            func,
            thunk: None,
            cancel_hook,
            c_alias_ptr,
            kind: ResolvedTargetKind::CobolProgram,
            is_nonrec_initial: false,
            has_chaining: false,
        }
    }

    /// Attaches [`EntryProgramFlags`] (`NONREC_INITIAL` / `CHAINING`) metadata to `self`.
    ///
    /// # Arguments
    ///
    /// * `flags` - Strongly-typed [`EntryProgramFlags`] bitmask.
    #[must_use]
    pub const fn with_program_flags(mut self, flags: EntryProgramFlags) -> Self {
        self.is_nonrec_initial = flags.is_nonrec_initial();
        self.has_chaining = flags.has_chaining();
        self
    }

    /// Overrides the [`ResolvedTargetKind`] (`CobolProgram` vs `CompanionC`) on `self`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target classification.
    #[must_use]
    pub const fn with_target_kind(mut self, kind: ResolvedTargetKind) -> Self {
        self.kind = kind;
        self
    }

    /// Returns `true` when this target is a non-recursive `IS INITIAL` COBOL program.
    #[must_use]
    pub const fn is_nonrec_initial(self) -> bool {
        self.is_nonrec_initial
    }

    /// Returns `true` when this target declares `PROCEDURE DIVISION CHAINING`.
    #[must_use]
    pub const fn has_chaining(self) -> bool {
        self.has_chaining
    }

    /// Constructs a [`ResolvedEntrySymbol`] from a raw function pointer (`CALL prog-ptr`), returning
    /// `None` if `code_ptr` fails [`is_plausible_code_address`].
    ///
    /// # Arguments
    ///
    /// * `code_ptr` - Candidate C-ABI code pointer, or null.
    ///
    /// # Safety
    ///
    /// When [`is_plausible_code_address`] holds, `code_ptr` must point to a valid C-ABI function
    /// whose module remains loaded for the duration of any call.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Audited C function-pointer reconstruction for `PROGRAM-POINTER` indirect `CALL`."
    )]
    pub unsafe fn from_raw_code_ptr(code_ptr: *const u8) -> Option<Self> {
        if !is_plausible_code_address(code_ptr.addr(), cfg!(target_family = "wasm")) {
            return None;
        }
        // SAFETY: Caller guarantees plausible `code_ptr` is a valid C-ABI code entrypoint.
        let func: extern "C" fn() -> i32 = unsafe { core::mem::transmute(code_ptr) };
        Some(Self::from_fn(func))
    }

    /// Returns [`ResolvedTargetKind`] (`CobolProgram` vs `CompanionC`).
    #[must_use]
    pub const fn target_kind(self) -> ResolvedTargetKind {
        self.kind
    }

    /// Invokes the resolved COBOL module entrypoint with zero arguments and returns its `i32` status.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Zero-argument `(0, null)` invocation of audited `CobolThunkFn`."
    )]
    pub fn call(self) -> i32 {
        self.thunk.map_or_else(
            || (self.func)(),
            |thunk_fn| {
                // SAFETY: `param_count == 0` with null `param_words` satisfies `CobolThunkFn` zero-arg contract.
                let ret = unsafe { thunk_fn(0, core::ptr::null()) };
                let [b0, b1, b2, b3, ..] = ret.to_le_bytes();
                i32::from_le_bytes([b0, b1, b2, b3])
            },
        )
    }

    /// Invokes a COBOL program (whose parameters are already on `ActiveModuleFrame`) or a companion
    /// C function passing `args` (`usize` pointer/scalar words) directly.
    ///
    /// # Arguments
    ///
    /// * `args` - Slice of pointer/scalar argument words.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] if `self` is a companion C function with `args.len() > 6`.
    ///
    /// # Safety
    ///
    /// When `self` wraps a companion C function, `args` must match its C-ABI signature.
    #[expect(
        unsafe_code,
        reason = "Forwards companion C dispatch to audited `call_cobol_or_c_u64`."
    )]
    pub unsafe fn call_cobol_or_c(self, args: &[usize]) -> Result<i64> {
        let widened: Vec<u64> = args.iter().map(|&w| w as u64).collect();
        // SAFETY: Forwarded from caller preconditions.
        unsafe { self.call_cobol_or_c_u64(&widened) }
    }

    /// Invokes a COBOL program or companion C function preserving full 64-bit `u64` argument words
    /// on both 32-bit (`wasm32`) and 64-bit targets.
    ///
    /// # Arguments
    ///
    /// * `args` - Slice of 64-bit pointer or `BY VALUE` scalar argument words.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] if `self` has no thunk and `args.len() > 6`.
    ///
    /// # Safety
    ///
    /// When `self` wraps a companion C function, `args` must match its C-ABI signature.
    #[expect(
        unsafe_code,
        reason = "Forwards companion C dispatch to audited `call_with_u64_args`."
    )]
    pub unsafe fn call_cobol_or_c_u64(self, args: &[u64]) -> Result<i64> {
        if self.kind == ResolvedTargetKind::CobolProgram && self.thunk.is_none() {
            return Ok(i64::from((self.func)()));
        }
        // SAFETY: Forwarded from caller preconditions for companion C targets.
        unsafe { self.call_with_u64_args(args) }
    }

    /// Invokes the resolved entrypoint passing `args` (`usize` pointer or `BY VALUE` scalar words).
    ///
    /// Uses [`CobolThunkFn`] when available (supporting arbitrary parameter counts), or dispatches
    /// `0..=6` direct C-ABI pointer/word arguments for companion C functions.
    ///
    /// # Arguments
    ///
    /// * `args` - Slice of pointer/scalar argument words.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] if `self` has no COBOL thunk and `args.len() > 6`.
    ///
    /// # Safety
    ///
    /// When `self` wraps a raw C companion function without a COBOL thunk, the target C function's
    /// ABI parameter count and word/pointer parameter types must be compatible with `args`.
    #[expect(
        unsafe_code,
        reason = "Delegates `usize` arguments to audited `call_with_u64_args`."
    )]
    pub unsafe fn call_with_args(self, args: &[usize]) -> Result<i64> {
        let widened: Vec<u64> = args.iter().map(|&w| w as u64).collect();
        // SAFETY: Forwarded from caller preconditions.
        unsafe { self.call_with_u64_args(&widened) }
    }

    /// Invokes the resolved entrypoint preserving full 64-bit `u64` argument words (`BY VALUE SIZE 8`
    /// safe on 32-bit `wasm32`).
    ///
    /// # Arguments
    ///
    /// * `args` - Slice of 64-bit pointer or `BY VALUE` scalar argument words.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] if `self` has no COBOL thunk and `args.len() > 6`.
    ///
    /// # Safety
    ///
    /// When `self` wraps a raw C companion function without a COBOL thunk, the target C function's
    /// ABI parameter count and word/pointer parameter types must be compatible with `args`.
    #[expect(
        unsafe_code,
        reason = "Audited C-ABI companion arity dispatch across `0..=6` word/pointer arguments."
    )]
    pub unsafe fn call_with_u64_args(self, args: &[u64]) -> Result<i64> {
        if let Some(thunk_fn) = self.thunk {
            let word_count = i32::try_from(args.len()).unwrap_or(i32::MAX);
            // SAFETY: `args` is a live `u64` slice spanning `word_count` readable words, and caller
            // upholds `self.thunk`'s C-ABI argument invariants.
            return Ok(unsafe { thunk_fn(word_count, args.as_ptr()) });
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Direct unthunked native C register dispatch uses machine word `usize`."
        )]
        let narrow: Vec<usize> = args.iter().map(|&w| w as usize).collect();
        let code = self.func as *const ();
        // SAFETY: Caller guarantees C-ABI compatibility for `code` across `0..=6` word/pointer args.
        let ret = unsafe { dispatch_unthunked_c_companion(code, &narrow, args.len()) }?;
        Ok(ret as i64)
    }

    /// Executes the module's optional `CANCEL` state-reset hook, returning `true` when present.
    #[must_use]
    pub fn reset_state(self) -> bool {
        self.cancel_hook.is_some_and(|hook| {
            hook();
            true
        })
    }

    /// Returns `true` if this entrypoint carries an arity-generic [`CobolThunkFn`].
    #[must_use]
    pub const fn has_thunk(self) -> bool {
        self.thunk.is_some()
    }

    /// Returns `true` if this entrypoint carries a [`CancelResetFn`] hook.
    #[must_use]
    pub const fn has_cancel_hook(self) -> bool {
        self.cancel_hook.is_some()
    }

    /// Returns the raw code address of the internal entrypoint as `*const u8`.
    #[must_use]
    pub fn as_fn_ptr(self) -> *const u8 {
        (self.func as *const ()).cast::<u8>()
    }

    /// Returns the optional C-ABI wrapper address (`@<raw_c_alias>`) if present.
    #[must_use]
    pub const fn c_alias_addr(self) -> Option<usize> {
        self.c_alias_ptr
    }

    /// Returns the C-ABI callable function pointer (`@<raw_c_alias>` when available, else `func`)
    /// suitable for direct invocation from C (`cob_resolve`, `SET prog-ptr TO ENTRY`).
    #[must_use]
    pub fn c_callable_fn_ptr(self) -> *const u8 {
        self.c_alias_ptr
            .map_or_else(|| self.as_fn_ptr(), core::ptr::with_exposed_provenance)
    }
}

/// Dispatches an unthunked companion C entrypoint across `0..=6` `usize` arguments on `powerpc64le`.
///
/// Invokes a 9-word `ELFv2` prototype so the caller allocates the 64-byte Parameter Save Area
/// (`[r1 + 32 .. r1 + 96]`) required by variadic C callees (`int fn(void *p1, ...)`).
///
/// # Arguments
///
/// * `code` - Raw function pointer to the companion C symbol.
/// * `narrow` - Machine-word argument slice (`0..=6` elements).
/// * `raw_len` - Original `u64` argument count for error reporting when `> 6`.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] when `narrow.len() > 6`.
///
/// # Safety
///
/// `code` must reference a C-ABI function compatible with `narrow.len()` word/pointer parameters.
#[cfg(all(target_arch = "powerpc64", target_endian = "little"))]
#[expect(
    unsafe_code,
    reason = "Audited PowerPC64 ELFv2 companion C dispatch with Parameter Save Area allocation."
)]
unsafe fn dispatch_unthunked_c_companion(
    code: *const (),
    narrow: &[usize],
    raw_len: usize,
) -> Result<isize> {
    if narrow.len() > 6 {
        return Err(CoblangError::DynamicModuleLoad {
            module_name: String::from("<c-companion>"),
            searched_paths: String::new(),
            message: format!(
                "direct C target call with {raw_len} arguments exceeds 6-arg companion limit"
            ),
        });
    }
    let a0 = narrow.first().copied().unwrap_or(0);
    let a1 = narrow.get(1).copied().unwrap_or(0);
    let a2 = narrow.get(2).copied().unwrap_or(0);
    let a3 = narrow.get(3).copied().unwrap_or(0);
    let a4 = narrow.get(4).copied().unwrap_or(0);
    let a5 = narrow.get(5).copied().unwrap_or(0);
    // SAFETY: Under PowerPC64 ELFv2 ABI Section 2.2.2.2, invoking `RawCFnPpc64LeSaveArea` passes
    // `a0..a5` in `r3..r8` (`r12 = code`) and allocates a 72-byte (>= 64-byte) Parameter Save Area
    // at `[r1 + 32 .. r1 + 104]` so variadic C prologues spill `r3..r10` without corrupting locals.
    let f: RawCFnPpc64LeSaveArea = unsafe { core::mem::transmute(code) };
    Ok(f(a0, a1, a2, a3, a4, a5, 0, 0, 0))
}

/// Dispatches an unthunked companion C entrypoint across `0..=6` `usize` arguments using exact-arity
/// C-ABI function signatures.
///
/// # Arguments
///
/// * `code` - Raw function pointer to the companion C symbol.
/// * `narrow` - Machine-word argument slice (`0..=6` elements).
/// * `raw_len` - Original `u64` argument count for error reporting when `> 6`.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] when `narrow.len() > 6`.
///
/// # Safety
///
/// `code` must reference a C-ABI function compatible with `narrow.len()` word/pointer parameters.
#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
#[expect(
    unsafe_code,
    reason = "Audited C-ABI companion arity dispatch across `0..=6` word/pointer arguments."
)]
unsafe fn dispatch_unthunked_c_companion(
    code: *const (),
    narrow: &[usize],
    raw_len: usize,
) -> Result<isize> {
    let ret: isize = match narrow {
        [] => {
            // SAFETY: Caller guarantees 0-arg C-ABI compatibility.
            let f: RawCFn0 = unsafe { core::mem::transmute(code) };
            f()
        }
        &[a0] => {
            // SAFETY: Caller guarantees 1-arg C-ABI compatibility.
            let f: RawCFn1 = unsafe { core::mem::transmute(code) };
            f(a0)
        }
        &[a0, a1] => {
            // SAFETY: Caller guarantees 2-arg C-ABI compatibility.
            let f: RawCFn2 = unsafe { core::mem::transmute(code) };
            f(a0, a1)
        }
        &[a0, a1, a2] => {
            // SAFETY: Caller guarantees 3-arg C-ABI compatibility.
            let f: RawCFn3 = unsafe { core::mem::transmute(code) };
            f(a0, a1, a2)
        }
        &[a0, a1, a2, a3] => {
            // SAFETY: Caller guarantees 4-arg C-ABI compatibility.
            let f: RawCFn4 = unsafe { core::mem::transmute(code) };
            f(a0, a1, a2, a3)
        }
        &[a0, a1, a2, a3, a4] => {
            // SAFETY: Caller guarantees 5-arg C-ABI compatibility.
            let f: RawCFn5 = unsafe { core::mem::transmute(code) };
            f(a0, a1, a2, a3, a4)
        }
        &[a0, a1, a2, a3, a4, a5] => {
            // SAFETY: Caller guarantees 6-arg C-ABI compatibility.
            let f: RawCFn6 = unsafe { core::mem::transmute(code) };
            f(a0, a1, a2, a3, a4, a5)
        }
        _ => {
            return Err(CoblangError::DynamicModuleLoad {
                module_name: String::from("<c-companion>"),
                searched_paths: String::new(),
                message: format!(
                    "direct C target call with {raw_len} arguments exceeds 6-arg companion limit"
                ),
            });
        }
    };
    Ok(ret)
}

/// Formats a raw `dlerror()` pointer (`null` or NUL-terminated C string) into an owned message.
///
/// # Arguments
///
/// * `ptr` - Pointer returned by `dlerror()`, or null.
///
/// # Safety
///
/// When non-null, `ptr` must reference a valid NUL-terminated C string.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited C-string conversion of `dlerror()` result pointer."
)]
pub unsafe fn format_dlerror_ptr(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::from("unknown dynamic linker error")
    } else {
        // SAFETY: Caller guarantees non-null `ptr` points to a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(windows)]
/// Formats a Win32 error code and decoded UTF-16 message slice into a trimmed diagnostic string.
///
/// # Arguments
///
/// * `code` - Raw Win32 error code returned by `GetLastError`.
/// * `utf16_units` - UTF-16 slice populated by `FormatMessageW` (`empty` when unmapped).
#[must_use]
fn format_win32_error_slice(code: u32, utf16_units: &[u16]) -> String {
    if utf16_units.is_empty() {
        format!("Win32 error {code}")
    } else {
        String::from_utf16_lossy(utf16_units).trim().to_owned()
    }
}

/// Reads the most recent dynamic linker error (`dlerror()` on Unix, `GetLastError()`/`FormatMessageW` on Windows).
#[must_use]
fn last_dlerror_message() -> String {
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Audited inspection of thread-local `dlerror()` C string."
    )]
    // SAFETY: `dlerror` returns either null or a valid thread-local NUL-terminated C string.
    unsafe {
        format_dlerror_ptr(dlerror())
    }
    #[cfg(windows)]
    #[expect(
        unsafe_code,
        reason = "Audited `GetLastError` + `FormatMessageW` stack-buffer error formatting."
    )]
    // SAFETY: `buf` is a stack-allocated 512-`u16` buffer passed with its exact element capacity.
    unsafe {
        let code = win32_dl::GetLastError();
        let mut buf = [0_u16; 512];
        let len = win32_dl::FormatMessageW(
            WIN32_FORMAT_MESSAGE_FLAGS,
            core::ptr::null(),
            code,
            0,
            buf.as_mut_ptr(),
            512,
            core::ptr::null(),
        ) as usize;
        format_win32_error_slice(code, buf.get(..len).unwrap_or(&[]))
    }
    #[cfg(target_family = "wasm")]
    {
        String::from("external shared-object dlopen is unsupported inside WebAssembly guest")
    }
}

/// Looks up a single mangled ASCII symbol inside `raw_handle`.
///
/// # Arguments
///
/// * `raw_handle` - Valid open `dlopen` / `HMODULE` handle.
/// * `mangled` - Mangled ASCII symbol string without interior NUL bytes.
fn dlsym_mangled_ptr(raw_handle: NonNull<c_void>, mangled: &str) -> Option<NonNull<c_void>> {
    let c_bytes = nul_terminated_mangled_bytes(mangled);
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Audited `dlsym` lookup on validated `dlopen` handle and NUL-terminated buffer."
    )]
    // SAFETY: `raw_handle` is a valid open `dlopen` handle and `c_bytes` ends with a trailing `0` byte.
    unsafe {
        let _ignored = dlerror();
        NonNull::new(dlsym(
            raw_handle.as_ptr(),
            c_bytes.as_ptr().cast::<c_char>(),
        ))
    }
    #[cfg(windows)]
    #[expect(
        unsafe_code,
        reason = "Audited `GetProcAddress` lookup on validated `HMODULE` and NUL-terminated symbol."
    )]
    // SAFETY: `raw_handle` is a valid open `HMODULE` and `c_bytes` ends with a trailing `0` byte.
    unsafe {
        NonNull::new(win32_dl::GetProcAddress(
            raw_handle.as_ptr(),
            c_bytes.as_ptr().cast::<c_char>(),
        ))
    }
    #[cfg(target_family = "wasm")]
    {
        _ = (raw_handle, c_bytes);
        None
    }
}

/// Converts raw `dlsym` pointers into a [`ResolvedEntrySymbol`].
///
/// # Arguments
///
/// * `sym_ptr` - Non-null primary symbol address.
/// * `thunk_ptr` - Optional `__coblang_thunk_*` address.
/// * `cancel_ptr` - Optional `__coblang_cancel_*` address.
/// * `c_alias_ptr` - Optional C-ABI wrapper address (`@<raw_c>`).
/// * `kind` - Whether `sym_ptr` is a compiled COBOL entrypoint or a companion C function.
///
/// # Safety
///
/// Non-null pointers must reference valid `extern "C"` entrypoints with matching signatures
/// whose backing module stays loaded for the lifetime of any invocation.
#[expect(
    unsafe_code,
    reason = "Audited function-pointer casts of `dlsym` symbol addresses."
)]
unsafe fn symbol_from_raw_ptrs(
    sym_ptr: NonNull<c_void>,
    thunk_ptr: Option<NonNull<c_void>>,
    cancel_ptr: Option<NonNull<c_void>>,
    c_alias_ptr: Option<NonNull<c_void>>,
    kind: ResolvedTargetKind,
) -> ResolvedEntrySymbol {
    // SAFETY: Caller guarantees `sym_ptr` is a valid C-ABI code entrypoint.
    let func: extern "C" fn() -> i32 = unsafe { core::mem::transmute(sym_ptr.as_ptr()) };
    // SAFETY: Caller guarantees `thunk_ptr`, if present, is a valid `CobolThunkFn`.
    let thunk: Option<CobolThunkFn> =
        thunk_ptr.map(|p| unsafe { core::mem::transmute(p.as_ptr()) });
    // SAFETY: Caller guarantees `cancel_ptr`, if present, is a valid `CancelResetFn`.
    let cancel_hook: Option<CancelResetFn> =
        cancel_ptr.map(|p| unsafe { core::mem::transmute(p.as_ptr()) });
    ResolvedEntrySymbol {
        func,
        thunk,
        cancel_hook,
        c_alias_ptr: c_alias_ptr.map(|p| p.as_ptr().expose_provenance()),
        kind,
        is_nonrec_initial: false,
        has_chaining: false,
    }
}

/// Appends a trailing NUL byte to a mangled ASCII symbol (guaranteed free of interior NUL bytes).
///
/// # Arguments
///
/// * `mangled` - Mangled ASCII identifier produced by [`mangle_program_symbol`].
#[must_use]
fn nul_terminated_mangled_bytes(mangled: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(mangled.len().saturating_add(1));
    bytes.extend_from_slice(mangled.as_bytes());
    bytes.push(0);
    bytes
}

/// Resolves only the canonical COBOL `__coblang_prog_<ENCODED>` entry symbol (plus optional
/// COBOL thunk, `CANCEL` hook, C-ABI wrapper, and `INITIAL`/`CHAINING` markers) inside `raw_handle`.
///
/// # Arguments
///
/// * `raw_handle` - Valid `dlopen` handle.
/// * `module_name` - Logical COBOL module or `ENTRY` name.
fn lookup_cobol_canonical_in_raw_handle(
    raw_handle: NonNull<c_void>,
    module_name: &str,
) -> Option<ResolvedEntrySymbol> {
    let canon = mangle_program_symbol(module_name, SymbolMangleStyle::CobolCanonical);
    let sym_ptr = dlsym_mangled_ptr(raw_handle, &canon)?;
    let raw_c = mangle_program_symbol(module_name, SymbolMangleStyle::RawC);
    let thunk_sym = mangle_program_symbol(module_name, SymbolMangleStyle::CobolThunk);
    let cancel_sym = mangle_program_symbol(module_name, SymbolMangleStyle::CobolCancel);
    let nonrec_sym = format!("__coblang_nonrec_init_{canon}");
    let chain_sym = format!("__coblang_chaining_{canon}");
    let thunk_ptr = dlsym_mangled_ptr(raw_handle, &thunk_sym);
    let cancel_ptr = dlsym_mangled_ptr(raw_handle, &cancel_sym);
    let alias_ptr = dlsym_mangled_ptr(raw_handle, &raw_c);
    let is_nonrec_initial = dlsym_mangled_ptr(raw_handle, &nonrec_sym).is_some();
    let has_chaining = dlsym_mangled_ptr(raw_handle, &chain_sym).is_some();
    #[expect(
        unsafe_code,
        reason = "Audited assembly of COBOL `ResolvedEntrySymbol` from `dlsym` addresses."
    )]
    // SAFETY: `sym_ptr`, `thunk_ptr`, `cancel_ptr`, and `alias_ptr` were resolved from `raw_handle`.
    let entry = unsafe {
        symbol_from_raw_ptrs(
            sym_ptr,
            thunk_ptr,
            cancel_ptr,
            alias_ptr,
            ResolvedTargetKind::CobolProgram,
        )
    };
    let prog_flags = EntryProgramFlags::NONE
        .with_nonrec_initial_if(is_nonrec_initial)
        .with_chaining_if(has_chaining);
    Some(entry.with_program_flags(prog_flags))
}

/// Resolves canonical or C-fallback entry symbol (plus optional COBOL thunk, `CANCEL` hook, and
/// C-ABI wrapper) for `module_name` inside raw `dlopen` `handle`.
///
/// # Arguments
///
/// * `raw_handle` - Valid `dlopen` handle.
/// * `module_name` - Logical COBOL module name.
fn lookup_symbol_in_raw_handle(
    raw_handle: NonNull<c_void>,
    module_name: &str,
) -> Option<ResolvedEntrySymbol> {
    if let Some(entry) = lookup_cobol_canonical_in_raw_handle(raw_handle, module_name) {
        return Some(entry);
    }
    let trimmed = module_name.trim();
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let raw_c = mangle_program_symbol(trimmed, SymbolMangleStyle::RawC);
    if let Some(sym_ptr) = dlsym_mangled_ptr(raw_handle, &raw_c) {
        #[expect(
            unsafe_code,
            reason = "Audited assembly of companion C `ResolvedEntrySymbol` from `dlsym` address."
        )]
        // SAFETY: `sym_ptr` was resolved from `raw_handle` via `dlsym`.
        let entry = unsafe {
            symbol_from_raw_ptrs(sym_ptr, None, None, None, ResolvedTargetKind::CompanionC)
        };
        return Some(entry);
    }
    None
}

/// Opens a specific shared-library file `lib_path` and resolves `module_name`.
///
/// # Arguments
///
/// * `lib_path` - Filesystem path to `.so` or `.dylib` module.
/// * `module_name` - Logical COBOL program/entry name to look up.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `lib_path` contains interior NUL bytes,
/// `dlopen` fails, or neither canonical nor C entry symbols exist in the library.
pub fn load_module_from_file(
    lib_path: &Path,
    module_name: &str,
) -> Result<(LoadedModuleHandle, ResolvedEntrySymbol)> {
    let path_str = lib_path.to_string_lossy().into_owned();
    let handle = open_shared_object_named(lib_path, module_name, SymbolVisibilityScope::Local)?;

    let Some(entry) = lookup_symbol_in_raw_handle(handle.raw, module_name) else {
        return Err(CoblangError::DynamicModuleLoad {
            module_name: String::from(module_name),
            searched_paths: path_str,
            message: format!("entry symbol for `{module_name}` not found in shared object"),
        });
    };
    Ok((handle, entry))
}

/// Global mutex-protected map of statically linked translation-unit COBOL entrypoints registered via `@llvm.global_ctors`.
fn static_tu_entry_table() -> &'static Mutex<std::collections::BTreeMap<String, ResolvedEntrySymbol>>
{
    /// Static constructor registration table for WebAssembly and static executables.
    static TABLE: OnceLock<Mutex<std::collections::BTreeMap<String, ResolvedEntrySymbol>>> =
        OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::BTreeMap::new()))
}

/// Registers a statically compiled COBOL `PROGRAM-ID` or `ENTRY` point in the current-process static TU table.
///
/// # Arguments
///
/// * `module_name` - Logical COBOL program or `ENTRY` name (case-insensitively indexed).
/// * `symbol` - Resolved in-binary COBOL entrypoint and metadata flags.
pub fn register_static_tu_entry(module_name: &str, symbol: ResolvedEntrySymbol) {
    let key = module_name.trim().to_ascii_uppercase();
    if key.is_empty() {
        return;
    }
    static_tu_entry_table()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, symbol);
}

/// Looks up a statically compiled COBOL `PROGRAM-ID` or `ENTRY` point in the current-process static TU table.
///
/// # Arguments
///
/// * `module_name` - Logical COBOL program or `ENTRY` name.
#[must_use]
pub fn lookup_static_tu_entry(module_name: &str) -> Option<ResolvedEntrySymbol> {
    let key = module_name.trim().to_ascii_uppercase();
    static_tu_entry_table()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .copied()
}

/// Looks up a statically compiled COBOL `PROGRAM-ID` or `ENTRY` point by raw function or C-alias pointer address.
///
/// # Arguments
///
/// * `code_addr` - Candidate function or C-alias pointer address.
#[must_use]
pub fn lookup_static_tu_code_ptr(code_addr: usize) -> Option<(ResolvedEntrySymbol, String)> {
    if code_addr == 0 {
        return None;
    }
    static_tu_entry_table()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(_, sym)| {
            sym.as_fn_ptr().expose_provenance() == code_addr
                || sym.c_alias_addr() == Some(code_addr)
        })
        .map(|(name, &sym)| (sym, name.clone()))
}

/// Searches the current process image (`dlopen(NULL)` on Unix, `.exe` + `K32EnumProcessModules` on Windows, or `@llvm.global_ctors` static TU table on WebAssembly) for `module_name`.
///
/// # Arguments
///
/// * `module_name` - Logical COBOL program/entry name.
#[must_use]
pub fn resolve_in_current_process(
    module_name: &str,
) -> Option<(LoadedModuleHandle, ResolvedEntrySymbol)> {
    if let Some(host_entry) = query_wasm_host_module_loader(module_name) {
        return Some((
            LoadedModuleHandle {
                raw: NonNull::dangling(),
                owns_os_handle: false,
            },
            host_entry,
        ));
    }
    #[cfg(unix)]
    {
        if module_name.contains('\0') {
            return None;
        }
        #[expect(
            unsafe_code,
            reason = "Audited `dlopen(NULL, RTLD_OPEN_FLAGS)` query against current process image."
        )]
        // SAFETY: Passing null filename to `dlopen` is standard POSIX behavior returning the global process handle.
        let raw_opt = unsafe { NonNull::new(dlopen(core::ptr::null(), RTLD_OPEN_FLAGS)) };
        raw_opt.and_then(|raw| {
            let handle = LoadedModuleHandle {
                raw,
                owns_os_handle: true,
            };
            let entry = lookup_symbol_in_raw_handle(handle.raw, module_name)?;
            Some((handle, entry))
        })
    }
    #[cfg(windows)]
    {
        if module_name.contains('\0') {
            return None;
        }
        for raw in enumerate_process_hmodules() {
            let visible = windows_visibility_tracker()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_globally_visible(raw.as_ptr().expose_provenance());
            if visible && let Some(entry) = lookup_symbol_in_raw_handle(raw, module_name) {
                let mut pinned: *mut c_void = core::ptr::null_mut();
                #[expect(
                    unsafe_code,
                    reason = "Audited `GetModuleHandleExW` refcount pin on resolved process `HMODULE`."
                )]
                // SAFETY: `raw` is a live `HMODULE` base address enumerated in the current process.
                unsafe {
                    let _ignored = win32_dl::GetModuleHandleExW(
                        WIN32_GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                        raw.as_ptr().cast::<u16>(),
                        &raw mut pinned,
                    );
                }
                return NonNull::new(pinned).map(|nn| {
                    (
                        LoadedModuleHandle {
                            raw: nn,
                            owns_os_handle: true,
                        },
                        entry,
                    )
                });
            }
        }
        None
    }
    #[cfg(target_family = "wasm")]
    {
        lookup_static_tu_entry(module_name).map(|entry| {
            (
                LoadedModuleHandle {
                    raw: NonNull::dangling(),
                    owns_os_handle: false,
                },
                entry,
            )
        })
    }
}

/// Splits a `COB_LIBRARY_PATH` / `COB_FILE_PATH` / `COB_PRE_LOAD` path list on `;`, `:`, and `${PATHSEP}`,
/// preserving Windows drive-letter prefixes (`C:\...` and `C:/...`).
///
/// # Arguments
///
/// * `raw` - Raw environment path list string.
#[must_use]
pub fn split_cobol_search_path_list(raw: &str) -> Vec<PathBuf> {
    let norm = raw.replace("${PATHSEP}", ";").replace("$PATHSEP", ";");
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = norm.chars().peekable();
    while let Some(ch) = chars.next() {
        let is_drive_colon = ch == ':'
            && cur.len() == 1
            && cur.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && chars
                .peek()
                .is_some_and(|&next_ch| next_ch == '/' || next_ch == '\\');
        if ch == ';' || (ch == ':' && !is_drive_colon) {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                out.push(PathBuf::from(trimmed));
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        out.push(PathBuf::from(trimmed));
    }
    out
}

/// Builds candidate shared-object filenames for `module_name` across `.dll`, `.dylib`, and `.so`.
///
/// # Arguments
///
/// * `module_name` - Trimmed COBOL module identifier.
#[must_use]
pub fn candidate_library_filenames(module_name: &str) -> Vec<String> {
    #[cfg(windows)]
    let os = TargetOsFamily::Windows;
    #[cfg(target_family = "wasm")]
    let os = TargetOsFamily::Wasi;
    #[cfg(not(any(windows, target_family = "wasm")))]
    let os = TargetOsFamily::Linux;
    candidate_library_filenames_for_os(module_name, os)
}

/// Builds candidate shared-object filenames for `(module_name, os_family)`, ordering `.dll` first on Windows.
///
/// # Arguments
///
/// * `module_name` - Trimmed COBOL module identifier.
/// * `os_family` - Target OS family governing extension search order.
#[must_use]
pub fn candidate_library_filenames_for_os(
    module_name: &str,
    os_family: TargetOsFamily,
) -> Vec<String> {
    let trimmed = module_name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let mut stems = vec![String::from(trimmed)];
    if lower != trimmed {
        stems.push(lower);
    }
    let exts: &[&str] = if os_family == TargetOsFamily::Windows {
        &["dll", "so"]
    } else if os_family.is_wasm_family() {
        &["wasm"]
    } else {
        &["dylib", "so"]
    };
    let mut out = Vec::with_capacity(stems.len().saturating_mul(4));
    for stem in stems {
        for ext in exts {
            out.push(format!("{stem}.{ext}"));
            out.push(format!("lib{stem}.{ext}"));
        }
    }
    out
}

/// Resolves and loads `module_name` across current-process symbols first, then `search_dirs`.
///
/// # Arguments
///
/// * `module_name` - Target COBOL module identifier (`CALL "mod1"`).
/// * `search_dirs` - Ordered directory list (`COB_LIBRARY_PATH` entries followed by `.`).
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if no matching shared module or symbol is found.
pub fn resolve_and_load_module(
    module_name: &str,
    search_dirs: &[PathBuf],
) -> Result<(LoadedModuleHandle, ResolvedEntrySymbol)> {
    resolve_and_load_module_impl(module_name, search_dirs, true, SiblingScanPolicy::Enabled)
}

/// Resolves and loads `module_name` solely from external shared objects in `search_dirs`, skipping
///
/// `resolve_in_current_process` (used when an in-binary nested program with the same name is
/// hidden by ISO COBOL containment visibility rules).
///
/// # Arguments
///
/// * `module_name` - Target COBOL module identifier.
/// * `search_dirs` - Ordered directory list (`COB_LIBRARY_PATH` entries followed by `.`).
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if no matching external shared object is found.
pub fn resolve_and_load_module_external_only(
    module_name: &str,
    search_dirs: &[PathBuf],
) -> Result<(LoadedModuleHandle, ResolvedEntrySymbol)> {
    resolve_and_load_module_impl(module_name, search_dirs, false, SiblingScanPolicy::Enabled)
}

/// Policy controlling whether module resolution falls back to scanning sibling `.so`/`.dylib`
/// files in `search_dirs` for primary COBOL programs or C companion routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SiblingScanPolicy {
    /// Scan sibling shared objects when no filename match exists (`CALL` resolution).
    Enabled,
    /// Match only explicit paths or DSO filenames matching the requested stem (`cobcrun`).
    Disabled,
}

/// Checks whether `path` is a regular file beginning with a 4-byte ELF or Mach-O binary magic header.
///
/// Used as a fallback when a COBOL module was compiled without a `.so`/`.dylib` extension (`0148`).
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
fn is_macho_or_elf_file(path: &Path) -> bool {
    let Some(magic) = dynload_read_prefix4(path) else {
        return false;
    };
    matches!(
        magic,
        [0x7F, b'E', b'L', b'F']
            | [b'M', b'Z', ..]
            | [0x00, b'a', b's', b'm']
            | [0xCF | 0xCE, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF | 0xCE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
    )
}

/// Shared implementation of [`resolve_and_load_module`] and [`resolve_and_load_module_external_only`].
///
/// # Arguments
///
/// * `module_name` - Target COBOL module identifier.
/// * `search_dirs` - Ordered directory list.
/// * `allow_in_process` - Whether to query `resolve_in_current_process` before filesystem DSOs.
/// * `sibling_scan` - Whether to scan sibling DSOs when no matching library filename exists.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `module_name` is empty or cannot be opened/resolved.
fn resolve_and_load_module_impl(
    module_name: &str,
    search_dirs: &[PathBuf],
    allow_in_process: bool,
    sibling_scan: SiblingScanPolicy,
) -> Result<(LoadedModuleHandle, ResolvedEntrySymbol)> {
    let trimmed = module_name.trim();
    if trimmed.is_empty() {
        return Err(CoblangError::DynamicModuleLoad {
            module_name: String::new(),
            searched_paths: String::new(),
            message: String::from("empty dynamic CALL module name"),
        });
    }

    let req_path = Path::new(trimmed);
    let (explicit_parent, symbol_stem) = match req_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            let stem = req_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(trimmed);
            (Some(parent), stem)
        }
        _ => (None, trimmed),
    };

    if allow_in_process
        && explicit_parent.is_none()
        && let Some(found) = resolve_in_current_process(symbol_stem)
    {
        return Ok(found);
    }

    let filenames = candidate_library_filenames(symbol_stem);
    let mut searched = Vec::new();
    let mut last_err: Option<CoblangError> = None;

    let owned_parent_dirs: Option<Vec<PathBuf>> = explicit_parent.map(|parent| {
        if parent.is_absolute() {
            vec![parent.to_path_buf()]
        } else {
            let mut v = Vec::with_capacity(search_dirs.len() + 1);
            v.push(parent.to_path_buf());
            for d in search_dirs {
                v.push(d.join(parent));
            }
            v
        }
    });
    let dirs_to_scan: &[PathBuf] = owned_parent_dirs.as_deref().unwrap_or(search_dirs);

    if req_path.extension().is_some() && dynload_is_file(req_path) {
        searched.push(req_path.display().to_string());
        match load_module_from_file(req_path, symbol_stem) {
            Ok(pair) => return Ok(pair),
            Err(err) => last_err = Some(err),
        }
    }

    for dir in dirs_to_scan {
        for fname in &filenames {
            let candidate = dir.join(fname);
            searched.push(candidate.display().to_string());
            if dynload_is_file(&candidate) {
                match load_module_from_file(&candidate, symbol_stem) {
                    Ok(pair) => return Ok(pair),
                    Err(err) => last_err = Some(err),
                }
            }
        }
    }

    if last_err.is_none() {
        let lower_stem = symbol_stem.to_ascii_lowercase();
        let mut bare_stems = vec![symbol_stem];
        if lower_stem != symbol_stem {
            bare_stems.push(lower_stem.as_str());
        }
        for dir in dirs_to_scan {
            for bstem in &bare_stems {
                let cand = dir.join(bstem);
                if is_macho_or_elf_file(&cand) {
                    searched.push(cand.display().to_string());
                    match load_module_from_file(&cand, symbol_stem) {
                        Ok(pair) => return Ok(pair),
                        Err(err) => last_err = Some(err),
                    }
                }
            }
        }
    }

    if let Some(err) = last_err {
        return Err(err);
    }

    if sibling_scan == SiblingScanPolicy::Enabled
        && let Some(pair) = scan_sibling_dsos_for_primary_program(dirs_to_scan, symbol_stem)
    {
        return Ok(pair);
    }

    Err(CoblangError::DynamicModuleLoad {
        module_name: String::from(trimmed),
        searched_paths: searched.join(":"),
        message: String::from("shared module file not found"),
    })
}

/// Scans `.so`/`.dylib` files in `dirs` for a multi-unit DSO exporting primary COBOL program
///
/// `symbol_stem` (identified by `@__coblang_primary_<canon>` or `@__cobol_cancel_pending_<canon>`)
/// or a companion C routine (`ResolvedTargetKind::CompanionC`, e.g. `0035_call_by_value_to_c`).
///
/// # Arguments
///
/// * `dirs` - Candidate search directories.
/// * `symbol_stem` - Target COBOL `PROGRAM-ID` or companion C routine name.
#[must_use]
fn scan_sibling_dsos_for_primary_program(
    dirs: &[PathBuf],
    symbol_stem: &str,
) -> Option<(LoadedModuleHandle, ResolvedEntrySymbol)> {
    let canon = mangle_program_symbol(symbol_stem, SymbolMangleStyle::CobolCanonical);
    let primary_marker = format!("__coblang_primary_{canon}");
    let cancel_marker = format!("__cobol_cancel_pending_{canon}");
    for dir in dirs {
        let Some(entries) = dynload_read_dir(dir) else {
            continue;
        };
        for p in entries {
            let is_dso = p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("so")
                    || ext.eq_ignore_ascii_case("dylib")
                    || ext.eq_ignore_ascii_case("dll")
            });
            if !is_dso {
                continue;
            }
            if let Ok(handle) = open_shared_object_with_scope(&p, SymbolVisibilityScope::Local) {
                let is_primary_cobol = dlsym_mangled_ptr(handle.raw, &primary_marker).is_some()
                    || dlsym_mangled_ptr(handle.raw, &cancel_marker).is_some();
                if let Some(entry) = handle.lookup_entry(symbol_stem)
                    && (is_primary_cobol || entry.target_kind() == ResolvedTargetKind::CompanionC)
                {
                    return Some((handle, entry));
                }
            }
        }
    }
    None
}

impl LoadedModuleHandle {
    /// Looks up a COBOL or C entrypoint named `entry_name` inside this loaded shared object.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Logical COBOL `PROGRAM-ID`, `ENTRY`, or C symbol name.
    #[must_use]
    pub fn lookup_entry(&self, entry_name: &str) -> Option<ResolvedEntrySymbol> {
        lookup_symbol_in_raw_handle(self.raw, entry_name)
    }

    /// Looks up only a canonical COBOL `__coblang_prog_<ENCODED>` entrypoint inside this DSO.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Logical COBOL `PROGRAM-ID` or `ENTRY` name.
    #[must_use]
    pub fn lookup_cobol_entry(&self, entry_name: &str) -> Option<ResolvedEntrySymbol> {
        lookup_cobol_canonical_in_raw_handle(self.raw, entry_name)
    }

    /// Looks up a raw NUL-terminated C symbol `sym_cstr` inside this module handle.
    ///
    /// # Arguments
    ///
    /// * `sym_cstr` - NUL-terminated C symbol literal.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] if `sym_cstr` is absent from this handle.
    pub fn lookup_raw_c_symbol(&self, sym_cstr: &CStr) -> Result<NonNull<c_void>> {
        lookup_raw_symbol(self, sym_cstr)
    }
}

/// Opens `lib_path` with explicit [`SymbolVisibilityScope`] (`RTLD_LOCAL` vs `RTLD_GLOBAL`).
///
/// # Arguments
///
/// * `lib_path` - Path to `.dylib` or `.so` shared library.
/// * `scope` - Symbol visibility scope (`Local` vs `Global`).
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] if `lib_path` contains interior NUL bytes or `dlopen` fails.
pub fn open_shared_object_with_scope(
    lib_path: &Path,
    scope: SymbolVisibilityScope,
) -> Result<LoadedModuleHandle> {
    let path_str = lib_path.to_string_lossy().into_owned();
    open_shared_object_named(lib_path, &path_str, scope)
}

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
fn open_shared_object_named(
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
fn expand_preload_placeholders(raw_spec: &str) -> String {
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
fn lookup_raw_symbol(handle: &LoadedModuleHandle, sym_cstr: &CStr) -> Result<NonNull<c_void>> {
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
fn to_c_arg_buffer(text: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = text.bytes().filter(|&b| b != 0).collect();
    buf.push(0);
    buf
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

    cob_init_fn(argc, c_ptrs.as_ptr());
    let rc = entry.call();
    cob_tidy_fn();
    drop(kept_handles);
    let [exit_byte, _, _, _] = rc.to_le_bytes();
    Ok((exit_byte, failed_preloads))
}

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
fn parse_session_cli_args(args: &[String]) -> Option<ParsedSessionCli<'_>> {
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
fn resolve_cobcrun_target<'a>(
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
fn open_raw_pty_pair_with_backend(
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
fn wrap_pipe_pair(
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
fn open_conpty_session_with_backend(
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

#[cfg(test)]
/// Unit tests covering `open_raw_pty_pair`, `open_conpty_session`, and binary magic probing.
mod pty_tests {
    use super::*;
    #[cfg(unix)]
    use std::io::{Read, Write};

    #[cfg(unix)]
    /// Configurable mock [`PtyBackend`] for deterministic error-branch testing.
    struct MockPtyBackend {
        /// Return value of `openpt`.
        master_fd: c_int,
        /// Return value of `grant`.
        grant_rc: c_int,
        /// Return value of `unlock`.
        unlock_rc: c_int,
        /// Whether `slave_name` returns a non-null C string.
        has_name: bool,
        /// Return value of `open_slave`.
        slave_fd: c_int,
    }

    #[cfg(unix)]
    impl PtyBackend for MockPtyBackend {
        /// Returns configured `master_fd`.
        fn openpt(&self) -> c_int {
            self.master_fd
        }
        /// Returns configured `grant_rc`.
        ///
        /// # Arguments
        ///
        /// * `_master_fd` - Ignored master PTY descriptor.
        fn grant(&self, _master_fd: c_int) -> c_int {
            self.grant_rc
        }
        /// Returns configured `unlock_rc`.
        ///
        /// # Arguments
        ///
        /// * `_master_fd` - Ignored master PTY descriptor.
        fn unlock(&self, _master_fd: c_int) -> c_int {
            self.unlock_rc
        }
        /// Returns `"/dev/null"` or null based on `has_name`.
        ///
        /// # Arguments
        ///
        /// * `_master_fd` - Ignored master PTY descriptor.
        fn slave_name(&self, _master_fd: c_int) -> *const c_char {
            if self.has_name {
                c"/dev/null".as_ptr()
            } else {
                core::ptr::null()
            }
        }
        /// Returns configured `slave_fd`.
        ///
        /// # Arguments
        ///
        /// * `_path` - Ignored slave path pointer.
        fn open_slave(&self, _path: *const c_char) -> c_int {
            self.slave_fd
        }
        /// No-op close stub.
        ///
        /// # Arguments
        ///
        /// * `_fd` - Ignored descriptor.
        fn close_fd(&self, _fd: c_int) {}
        /// No-op raw mode stub.
        ///
        /// # Arguments
        ///
        /// * `_slave_fd` - Ignored slave descriptor.
        /// * `_ws` - Ignored terminal geometry.
        fn configure_slave_raw(&self, _slave_fd: c_int, _ws: &RawPtyWinsize) {}
        /// No-op nonblocking stub.
        ///
        /// # Arguments
        ///
        /// * `_master_fd` - Ignored master descriptor.
        fn set_master_nonblocking(&self, _master_fd: c_int) {}
    }

    #[cfg(unix)]
    /// Exercises real POSIX PTY allocation and all mock/invalid-fd branches.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn open_raw_pty_pair_and_all_failure_branches() {
        assert!(open_raw_pty_pair(0, 80, "pty_zero_rows").is_err());
        assert!(open_raw_pty_pair(25, 0, "pty_zero_cols").is_err());
        for (r, c) in [(0_u16, 80_u16), (25_u16, 80_u16)] {
            if let Ok((mut master_file, slave_fd)) = open_raw_pty_pair(r, c, "pty_live") {
                let mut slave_file = std::fs::File::from(slave_fd);
                assert!(slave_file.write_all(b"Z").is_ok());
                let mut buf = [0_u8; 1];
                assert_eq!(master_file.read(&mut buf).ok(), Some(1));
                assert_eq!(buf[0], b'Z');
            }
        }

        // Exercise invalid-fd branches on `PosixPtyBackend` helpers (`close`, `tcgetattr != 0`, `fcntl < 0`).
        let ws = RawPtyWinsize {
            row: 24,
            col: 80,
            xpixel: 0,
            ypixel: 0,
        };
        PosixPtyBackend.close_fd(-1);
        PosixPtyBackend.configure_slave_raw(-1, &ws);
        PosixPtyBackend.set_master_nonblocking(-1);

        assert_eq!(
            open_raw_pty_pair_with_backend(
                25,
                80,
                "t_ok",
                &MockPtyBackend {
                    master_fd: 3,
                    grant_rc: 0,
                    unlock_rc: 0,
                    has_name: true,
                    slave_fd: 4,
                },
            )
            .ok(),
            Some((3, 4))
        );
        for failing in [
            MockPtyBackend {
                master_fd: -1,
                grant_rc: 0,
                unlock_rc: 0,
                has_name: true,
                slave_fd: 4,
            },
            MockPtyBackend {
                master_fd: 3,
                grant_rc: -1,
                unlock_rc: 0,
                has_name: true,
                slave_fd: 4,
            },
            MockPtyBackend {
                master_fd: 3,
                grant_rc: 0,
                unlock_rc: -1,
                has_name: true,
                slave_fd: 4,
            },
            MockPtyBackend {
                master_fd: 3,
                grant_rc: 0,
                unlock_rc: 0,
                has_name: false,
                slave_fd: 4,
            },
            MockPtyBackend {
                master_fd: 3,
                grant_rc: 0,
                unlock_rc: 0,
                has_name: true,
                slave_fd: -1,
            },
        ] {
            assert!(open_raw_pty_pair_with_backend(25, 80, "t_err", &failing).is_err());
        }
    }

    #[cfg(windows)]
    /// Configurable mock [`Win32ConPtyBackend`] for deterministic error-branch testing.
    struct MockWin32ConPtyBackend {
        /// Number of `create_pipe` calls allowed to succeed (`0`, `1`, or `2`).
        pipes_ok: std::cell::Cell<u8>,
        /// `(hresult, hpcon)` returned by `create_pseudo_console`.
        pty_res: (i32, usize),
    }

    #[cfg(windows)]
    impl Win32ConPtyBackend for MockWin32ConPtyBackend {
        /// Succeeds while `pipes_ok > 0` by delegating to [`Kernel32ConPtyBackend`].
        fn create_pipe_raw(&self) -> (c_int, *mut c_void, *mut c_void) {
            let rem = self.pipes_ok.get();
            if rem == 0 {
                (0, core::ptr::null_mut(), core::ptr::null_mut())
            } else {
                self.pipes_ok.set(rem - 1);
                Kernel32ConPtyBackend.create_pipe_raw()
            }
        }

        /// Returns configured `pty_res`.
        ///
        /// # Arguments
        ///
        /// * `_coord` - Ignored terminal size.
        /// * `_pty_in` - Ignored input pipe handle.
        /// * `_pty_out` - Ignored output pipe handle.
        fn create_pseudo_console(
            &self,
            _coord: u32,
            _pty_in: *mut c_void,
            _pty_out: *mut c_void,
        ) -> (i32, usize) {
            self.pty_res
        }
    }

    #[cfg(windows)]
    /// Exercises Win32 `ConPTY`, `PeekNamedPipe`, `FormatMessageW`, `LoadLibraryExW`, and `resolve_in_current_process` branches.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn win32_conpty_and_dl_all_branches() {
        assert!(open_conpty_session(25, 0, "zero_c").is_err());
        for (r, c) in [(0_u16, 80_u16), (25_u16, 80_u16)] {
            if let Ok(sess) = open_conpty_session(r, c, "live_conpty") {
                assert_eq!(win32_pipe_available_bytes(&sess.host_output), 0);
            }
        }

        for (pipes_ok, pty_res) in [
            (0_u8, (0, 1)),
            (1_u8, (0, 1)),
            (2_u8, (-1, 1)),
            (2_u8, (0, 0)),
        ] {
            let mock = MockWin32ConPtyBackend {
                pipes_ok: std::cell::Cell::new(pipes_ok),
                pty_res,
            };
            assert!(open_conpty_session_with_backend(25, 80, "mock_err", &mock).is_err());
        }

        let reg_path = std::env::temp_dir().join(format!("coblang-peek-{}", std::process::id()));
        let miss_path = reg_path.with_extension("missing");
        let _ignored = std::fs::write(&reg_path, b"not_a_pipe");
        for p in [&miss_path, &reg_path] {
            if let Ok(reg_file) = std::fs::File::open(p) {
                assert_eq!(win32_pipe_available_bytes(&reg_file), 0);
            }
        }
        let _ignored = std::fs::remove_file(&reg_path);

        assert_eq!(format_win32_error_slice(126, &[]), "Win32 error 126");
        assert_eq!(
            format_win32_error_slice(5, &[b'O'.into(), b'K'.into()]),
            "OK"
        );

        assert!(
            open_shared_object_with_scope(Path::new("bad\0.dll"), SymbolVisibilityScope::Local)
                .is_err()
        );
        assert!(
            open_shared_object_with_scope(Path::new("kernel32.dll"), SymbolVisibilityScope::Local)
                .is_ok()
        );
        assert!(
            open_shared_object_with_scope(
                Path::new("C:\\definitely_missing_coblang_mod"),
                SymbolVisibilityScope::Global,
            )
            .is_err()
        );
        assert!(
            open_shared_object_with_scope(
                Path::new("C:\\definitely_missing_coblang_mod.dll"),
                SymbolVisibilityScope::Global,
            )
            .is_err()
        );

        assert!(resolve_in_current_process("BAD\0SYM").is_none());
        assert!(resolve_in_current_process("GetCurrentProcessId").is_some());
        assert!(resolve_in_current_process("DEFINITELY_MISSING_WIN32_SYMBOL_999").is_none());
    }

    /// Verifies `is_macho_or_elf_file` across missing, short, text, ELF, and Mach-O headers (`0148`).
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn macho_or_elf_extensionless_binary_probe() {
        let dir = std::env::temp_dir().join(format!("coblang-binprobe-{}", std::process::id()));
        let _ignored = std::fs::create_dir_all(&dir);
        assert!(!is_macho_or_elf_file(&dir.join("missing")));
        let short_p = dir.join("short");
        let _ignored = std::fs::write(&short_p, b"xy");
        assert!(!is_macho_or_elf_file(&short_p));
        let txt_p = dir.join("text");
        let _ignored = std::fs::write(&txt_p, b"IDENTIFICATION");
        assert!(!is_macho_or_elf_file(&txt_p));
        let elf_p = dir.join("ELFBIN");
        let _ignored = std::fs::write(&elf_p, [0x7F, b'E', b'L', b'F', 0, 0]);
        assert!(is_macho_or_elf_file(&elf_p));
        let macho_p = dir.join("machobin");
        let _ignored = std::fs::write(&macho_p, [0xCF, 0xFA, 0xED, 0xFE, 0, 0]);
        assert!(is_macho_or_elf_file(&macho_p));
        assert!(resolve_and_load_module("ELFBIN", std::slice::from_ref(&dir)).is_err());
        assert!(resolve_and_load_module("MACHObin", std::slice::from_ref(&dir)).is_err());
        let mz_p = dir.join("pebin");
        let _ignored = std::fs::write(&mz_p, [b'M', b'Z', 0x90, 0x00]);
        assert!(is_macho_or_elf_file(&mz_p));
        let _ignored = std::fs::remove_dir_all(&dir);
    }

    /// Covers [`register_static_tu_entry`], [`lookup_static_tu_entry`], and [`lookup_static_tu_code_ptr`].
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn static_tu_entry_registration_and_lookup_coverage() {
        /// Sample static TU entrypoint returning `17`.
        extern "C" fn sample_tu_fn() -> i32 {
            17
        }
        /// Second sample static TU entrypoint returning `23`.
        extern "C" fn sample_tu_alias_fn() -> i32 {
            23
        }
        let sym = ResolvedEntrySymbol::from_cobol_in_binary(sample_tu_fn, None, None);
        let sym_alias =
            ResolvedEntrySymbol::from_cobol_in_binary(sample_tu_alias_fn, Some(0xCAFE_1234), None);
        register_static_tu_entry("   ", sym);
        assert!(lookup_static_tu_entry("   ").is_none());
        assert!(lookup_static_tu_code_ptr(0).is_none());
        register_static_tu_entry("WASM_STATIC_TU_ALIAS", sym_alias);
        register_static_tu_entry("WASM_STATIC_TU_PROG", sym);
        let found = lookup_static_tu_entry(" wasm_static_tu_prog ");
        assert_eq!(found.map(ResolvedEntrySymbol::call), Some(17));
        assert_eq!(
            lookup_static_tu_entry("WASM_STATIC_TU_ALIAS").map(ResolvedEntrySymbol::call),
            Some(23)
        );
        let fn_addr = sym.as_fn_ptr().expose_provenance();
        assert_eq!(
            lookup_static_tu_code_ptr(fn_addr).map(|(_, n)| n),
            Some(String::from("WASM_STATIC_TU_PROG"))
        );
        assert_eq!(
            lookup_static_tu_code_ptr(0xCAFE_1234).map(|(_, n)| n),
            Some(String::from("WASM_STATIC_TU_ALIAS"))
        );
        assert!(lookup_static_tu_code_ptr(0xDEAD_9999).is_none());
    }

    /// Exercises custom [`DynloadFsProbe`] registration and reset to [`DynloadFsProbe::std_fs`].
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn custom_dynload_fs_probe_registration_and_reset() {
        /// Synthetic `is_file` probe returning `true` only for `"virtual.wasm"`.
        ///
        /// # Arguments
        ///
        /// * `p` - Candidate path.
        fn fake_is_file(p: &Path) -> bool {
            p == Path::new("virtual.wasm")
        }
        /// Synthetic `is_dir` probe returning `true` only for `"vdir"`.
        ///
        /// # Arguments
        ///
        /// * `p` - Candidate path.
        fn fake_is_dir(p: &Path) -> bool {
            p == Path::new("vdir")
        }
        /// Synthetic `read_dir` probe returning `"vdir"` for `"."`.
        ///
        /// # Arguments
        ///
        /// * `p` - Directory path.
        fn fake_read_dir(p: &Path) -> Option<Vec<PathBuf>> {
            (p == Path::new(".")).then(|| vec![PathBuf::from("vdir")])
        }
        /// Synthetic `read_prefix4` probe returning `\0asm` for `"vdir/sub.wasm"` and `"virtual.wasm"`.
        ///
        /// # Arguments
        ///
        /// * `p` - File path.
        fn fake_prefix4(p: &Path) -> Option<[u8; 4]> {
            (p == Path::new("vdir/sub.wasm") || p == Path::new("virtual.wasm")).then_some(*b"\0asm")
        }
        /// Synthetic `current_dir` probe returning `"/virtual_pwd"`.
        fn fake_cwd() -> PathBuf {
            PathBuf::from("/virtual_pwd")
        }

        register_dynload_fs_probe(Some(DynloadFsProbe {
            is_file: fake_is_file,
            is_dir: fake_is_dir,
            read_dir: fake_read_dir,
            read_prefix4: fake_prefix4,
            current_dir: fake_cwd,
        }));
        assert!(dynload_is_file(Path::new("virtual.wasm")));
        assert!(!dynload_is_file(Path::new("other.wasm")));
        assert!(dynload_is_dir(Path::new("vdir")));
        assert_eq!(
            dynload_read_dir(Path::new(".")),
            Some(vec![PathBuf::from("vdir")])
        );
        assert_eq!(dynload_read_dir(Path::new("missing")), None);
        assert_eq!(
            dynload_read_prefix4(Path::new("virtual.wasm")),
            Some(*b"\0asm")
        );
        assert_eq!(
            dynload_read_prefix4(Path::new("vdir/sub.wasm")),
            Some(*b"\0asm")
        );
        assert_eq!(dynload_read_prefix4(Path::new("other.wasm")), None);
        assert_eq!(dynload_current_dir(), PathBuf::from("/virtual_pwd"));
        assert!(is_macho_or_elf_file(Path::new("virtual.wasm")));
        assert_eq!(
            expand_preload_placeholders("$PWD/mod"),
            String::from("/virtual_pwd/mod")
        );

        register_dynload_fs_probe(None);
        assert!(!dynload_is_file(Path::new(
            "/definitely/missing/virtual.wasm"
        )));
    }
}
