//! Cohesive `dso_loader` submodule for `src`.

#[cfg(all(target_arch = "powerpc64", target_endian = "little"))]
use super::RawCFnPpc64LeSaveArea;

use super::{
    CancelResetFn, CobolThunkFn, DynloadFsProbe, EntryProgramFlags, LoadedModuleHandle,
    ModuleVisibilityTracker, ResolvedEntrySymbol, ResolvedTargetKind, SymbolMangleStyle,
    SymbolVisibilityScope, WasmHostModuleLoaderFn,
};

#[cfg(not(all(target_arch = "powerpc64", target_endian = "little")))]
use super::{RawCFn0, RawCFn1, RawCFn2, RawCFn3, RawCFn4, RawCFn5, RawCFn6};

#[cfg(unix)]
use crate::dlclose;

#[cfg(windows)]
use super::win32_dl;

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
use std::ptr::NonNull;

use coblang_common::{CoblangError, Result};

use std::collections::BTreeSet;

use std::fmt::Write as _;

use std::path::{Path, PathBuf};

use std::sync::{Mutex, OnceLock};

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
pub(super) fn default_probe_is_file(path: &Path) -> bool {
    path.is_file()
}

/// Default [`DynloadFsProbe::is_dir`] implementation backed by [`Path::is_dir`].
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
pub(super) fn default_probe_is_dir(path: &Path) -> bool {
    path.is_dir()
}

/// Default [`DynloadFsProbe::read_dir`] implementation backed by [`std::fs::read_dir`].
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
pub(super) fn default_probe_read_dir(dir: &Path) -> Option<Vec<PathBuf>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(rd.flatten().map(|e| e.path()).collect())
}

/// Default [`DynloadFsProbe::read_prefix4`] implementation backed by [`std::fs::File::open`].
///
/// # Arguments
///
/// * `path` - Candidate file path.
pub(super) fn default_probe_read_prefix4(path: &Path) -> Option<[u8; 4]> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path).ok()?;
    let mut hdr = [0_u8; 4];
    f.read_exact(&mut hdr).ok()?;
    Some(hdr)
}

/// Default [`DynloadFsProbe::current_dir`] implementation backed by [`std::env::current_dir`].
pub(super) fn default_probe_current_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_default()
}

/// Returns the process-wide [`DynloadFsProbe`] mutex slot.
pub(super) fn dynload_fs_probe_slot() -> &'static Mutex<DynloadFsProbe> {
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
pub(super) fn active_dynload_fs_probe() -> DynloadFsProbe {
    *dynload_fs_probe_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    /// Returns `true` if `addr` participates in global `resolve_in_current_process` scans.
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
pub(super) fn windows_visibility_tracker() -> &'static Mutex<ModuleVisibilityTracker> {
    /// Process-wide Windows dynamic-module visibility tracker singleton.
    static TRACKER: OnceLock<Mutex<ModuleVisibilityTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(ModuleVisibilityTracker::new()))
}

#[cfg(windows)]
/// Enumerates all `HMODULE` handles currently mapped in the calling Windows process.
pub(super) fn enumerate_process_hmodules() -> Vec<NonNull<c_void>> {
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

/// Encodes `trimmed` with uppercase ASCII alphanumerics and `_XX_` hex escapes after `prefix`.
///
/// # Arguments
///
/// * `prefix` - Symbol namespace prefix (`__coblang_prog_`, `__coblang_thunk_`, or `__coblang_cancel_`).
/// * `trimmed` - Whitespace-trimmed logical COBOL identifier.
#[must_use]
pub(super) fn encode_prefixed_cobol_symbol(prefix: &str, trimmed: &str) -> String {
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
pub(super) fn wasm_host_module_loader_slot() -> &'static Mutex<Option<WasmHostModuleLoaderFn>> {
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
        let narrow: Vec<usize> = args.iter().copied().map(u64_low_usize).collect();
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
pub(super) unsafe fn dispatch_unthunked_c_companion(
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
pub(super) unsafe fn dispatch_unthunked_c_companion(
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

/// Projects the target machine-word low bytes (`usize`) from a 64-bit ABI register word.
///
/// # Arguments
///
/// * `word` - 64-bit ABI register word.
#[must_use]
fn u64_low_usize(word: u64) -> usize {
    let mask = u64::try_from(usize::MAX).unwrap_or(u64::MAX);
    usize::try_from(word & mask).unwrap_or(0)
}
