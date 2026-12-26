//! Cohesive `c_companion_thunk` submodule for `src`.

#[cfg(windows)]
use super::dso_loader::{enumerate_process_hmodules, windows_visibility_tracker};

#[cfg(unix)]
use crate::RTLD_OPEN_FLAGS;

use super::pty_and_locks::{lookup_raw_symbol, open_shared_object_named};

#[cfg(all(unix, not(target_os = "macos")))]
use super::RTLD_OPEN_FLAGS;

use super::{
    CancelResetFn, CobolThunkFn, EntryProgramFlags, LoadedModuleHandle, ResolvedEntrySymbol,
    ResolvedTargetKind, SiblingScanPolicy, SymbolMangleStyle, SymbolVisibilityScope,
    dynload_is_file, dynload_read_dir, dynload_read_prefix4, mangle_program_symbol,
    query_wasm_host_module_loader,
};

#[cfg(windows)]
use super::{WIN32_FORMAT_MESSAGE_FLAGS, WIN32_GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS};

#[cfg(unix)]
use crate::dlerror;

#[cfg(unix)]
use crate::dlopen;

#[cfg(unix)]
use crate::dlsym;

use coblang_common::{CoblangError, Result, TargetOsFamily};

use std::ffi::{CStr, c_char, c_void};

use std::path::{Path, PathBuf};

use std::ptr::NonNull;

use std::sync::{Mutex, OnceLock};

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
pub(super) fn format_win32_error_slice(code: u32, utf16_units: &[u16]) -> String {
    if utf16_units.is_empty() {
        format!("Win32 error {code}")
    } else {
        String::from_utf16_lossy(utf16_units).trim().to_owned()
    }
}

/// Reads the most recent dynamic linker error (`dlerror()` on Unix, `GetLastError()`/`FormatMessageW` on Windows).
#[must_use]
pub(super) fn last_dlerror_message() -> String {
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
pub(super) fn dlsym_mangled_ptr(
    raw_handle: NonNull<c_void>,
    mangled: &str,
) -> Option<NonNull<c_void>> {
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
pub(super) unsafe fn symbol_from_raw_ptrs(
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
pub(super) fn nul_terminated_mangled_bytes(mangled: &str) -> Vec<u8> {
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
pub(super) fn lookup_cobol_canonical_in_raw_handle(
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
pub(super) fn lookup_symbol_in_raw_handle(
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
pub(super) fn static_tu_entry_table()
-> &'static Mutex<std::collections::BTreeMap<String, ResolvedEntrySymbol>> {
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

/// Checks whether `path` is a regular file beginning with a 4-byte ELF or Mach-O binary magic header.
///
/// Used as a fallback when a COBOL module was compiled without a `.so`/`.dylib` extension (`0148`).
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
pub(super) fn is_macho_or_elf_file(path: &Path) -> bool {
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
pub(super) fn resolve_and_load_module_impl(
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
pub(super) fn scan_sibling_dsos_for_primary_program(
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
