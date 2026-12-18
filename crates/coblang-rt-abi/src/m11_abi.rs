//! Audited clean-room C-ABI entrypoints for Milestone M11 (`ALLOCATE`, `FREE`, `BASED`/`LINKAGE`
//! null-dereference checks, `SET prog-ptr TO ENTRY`, `cob_malloc`, and `cob_free`).

use std::ffi::c_void;
use std::io::Write as _;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicUsize, Ordering};

use coblang_rt_core::{field_ops::evaluate_based_pointer, with_global_runtime};

use crate::read_raw_slice;

/// Armed `FILE STATUS` 2-byte address for `X"91"` function `46` (`LS_NULLS`) bad-char detection (`0` when disarmed).
static PENDING_X91_FSTAT_ADDR: AtomicUsize = AtomicUsize::new(0);
/// Open POSIX file descriptor monitored by [`PENDING_X91_FSTAT_ADDR`].
static PENDING_X91_FD: AtomicI32 = AtomicI32::new(-1);
/// Initial byte offset of [`PENDING_X91_FD`] before `READ` advances past the malformed control byte.
static PENDING_X91_INIT_OFF: AtomicI64 = AtomicI64::new(0);

/// Arms a one-shot `"71"` `FILE STATUS` override for `fstat_addr` once `fd` advances beyond `init_off`.
///
/// # Arguments
///
/// * `fstat_addr` - Writable 2-byte `FILE STATUS` item address (`0` to disarm).
/// * `fd` - Open `O_RDONLY` POSIX file descriptor.
/// * `init_off` - Byte offset prior to `READ`.
pub fn arm_x91_bad_char_fstat(fstat_addr: usize, fd: i32, init_off: i64) {
    PENDING_X91_FD.store(fd, Ordering::SeqCst);
    PENDING_X91_INIT_OFF.store(init_off, Ordering::SeqCst);
    PENDING_X91_FSTAT_ADDR.store(fstat_addr, Ordering::SeqCst);
}

/// Polls any armed `PENDING_X91_FSTAT_ADDR` and writes `"71"` once `PENDING_X91_FD` advances past `PENDING_X91_INIT_OFF`.
pub fn poll_armed_x91_bad_char_fstat() {
    let pending_addr = PENDING_X91_FSTAT_ADDR.load(Ordering::Relaxed);
    if pending_addr == 0 {
        return;
    }
    let fd = PENDING_X91_FD.load(Ordering::SeqCst);
    let init_off = PENDING_X91_INIT_OFF.load(Ordering::SeqCst);
    #[cfg(any(unix, windows))]
    #[expect(
        unsafe_code,
        reason = "Queries `lseek(fd, 0, SEEK_CUR)` and updates armed 2-byte `FILE STATUS` buffer."
    )]
    // SAFETY: `lseek(fd, 0, SEEK_CUR)` never mutates `fd`; `pending_addr` is a registered 2-byte `FILE STATUS` buffer.
    unsafe {
        #[cfg(windows)]
        unsafe extern "C" {
            /// Queries or repositions open file descriptor `fd` (`_lseeki64` on Windows UCRT).
            ///
            /// # Arguments
            ///
            /// * `fd` - Open UCRT file descriptor.
            /// * `offset` - 64-bit byte offset relative to `whence`.
            /// * `whence` - `SEEK_SET` (`0`), `SEEK_CUR` (`1`), or `SEEK_END` (`2`).
            #[link_name = "_lseeki64"]
            fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
        }
        #[cfg(not(windows))]
        unsafe extern "C" {
            /// Queries or repositions open POSIX file descriptor `fd`.
            ///
            /// # Arguments
            ///
            /// * `fd` - Open POSIX file descriptor.
            /// * `offset` - `off_t` byte offset relative to `whence`.
            /// * `whence` - `SEEK_SET` (`0`), `SEEK_CUR` (`1`), or `SEEK_END` (`2`).
            fn lseek(fd: i32, offset: isize, whence: i32) -> isize;
        }
        #[cfg(windows)]
        let cur_off = if fd <= -2 {
            crate::fileio_abi::access_open_x91_connector(fd, None)
        } else {
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| lseek(fd, 0, 1))
        };
        #[cfg(not(windows))]
        let cur_off = lseek(fd, 0, 1) as i64;
        if cur_off > init_off || cur_off < 0 {
            PENDING_X91_FSTAT_ADDR.store(0, Ordering::SeqCst);
            let dst = core::slice::from_raw_parts_mut(pending_addr as *mut u8, 2);
            dst.copy_from_slice(b"71");
        }
    }
    #[cfg(target_family = "wasm")]
    #[expect(
        unsafe_code,
        reason = "Updates armed 2-byte `FILE STATUS` buffer from pure-Rust X91 connector offset on WASM."
    )]
    {
        let cur_off = crate::fileio_abi::access_open_x91_connector(fd, None);
        if cur_off > init_off || cur_off < 0 {
            PENDING_X91_FSTAT_ADDR.store(0, Ordering::SeqCst);
            // SAFETY: `pending_addr` is a registered 2-byte `FILE STATUS` buffer in linear memory.
            let dst = unsafe { core::slice::from_raw_parts_mut(pending_addr as *mut u8, 2) };
            dst.copy_from_slice(b"71");
        }
    }
}

/// Maximum single COBOL heap or `EXTERNAL` segment allocation (`1 TiB`), rejecting bogus sizes cleanly.
const MAX_HEAP_ALLOC_BYTES: i64 = 1_i64 << 40;

/// 16-byte-aligned storage quantum backing `ALLOCATE`, `cob_malloc`, and `IS EXTERNAL` buffers.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedChunk([u8; 16]);

/// Allocates `alloc_len` (`>= 1`) bytes rounded up to 16-byte [`AlignedChunk`]s filled with `fill`.
///
/// # Arguments
///
/// * `alloc_len` - Positive byte length (`>= 1`).
/// * `fill` - Initial fill byte.
fn alloc_aligned_chunks(alloc_len: usize, fill: u8) -> *mut u8 {
    let chunks = alloc_len.div_ceil(16);
    if fill == 0 {
        let zeroed: Box<[core::mem::MaybeUninit<AlignedChunk>]> = Box::new_zeroed_slice(chunks);
        return Box::into_raw(zeroed).cast::<u8>();
    }
    let boxed: Box<[AlignedChunk]> = vec![AlignedChunk([fill; 16]); chunks].into_boxed_slice();
    Box::into_raw(boxed).cast::<u8>()
}

/// Reclaims a heap block previously allocated by [`alloc_aligned_chunks`] with `alloc_len`.
///
/// # Arguments
///
/// * `ptr` - Opaque base pointer originally returned by [`alloc_aligned_chunks`].
/// * `alloc_len` - Exact `alloc_len` recorded at allocation time.
///
/// # Safety
///
/// `(ptr, alloc_len)` must have been allocated by [`alloc_aligned_chunks`] and must be freed at most once.
#[expect(
    unsafe_code,
    reason = "Reconstructs `Box<[AlignedChunk]>` from tracked `(ptr, alloc_len)` pair."
)]
unsafe fn dealloc_aligned_chunks(ptr: *mut c_void, alloc_len: usize) {
    let chunks = alloc_len.div_ceil(16);
    let slice_ptr = core::ptr::slice_from_raw_parts_mut(ptr.cast::<AlignedChunk>(), chunks);
    // SAFETY: Guaranteed by caller and `HeapTracker` single-removal invariant.
    unsafe {
        drop(Box::from_raw(slice_ptr));
    }
}

/// Allocates a 16-byte-aligned heap buffer of `size.max(1)` bytes filled with `fill_byte`,
/// registering the block in the run-unit [`coblang_rt_core::heap::HeapTracker`].
///
/// Returns null if `size > MAX_HEAP_ALLOC_BYTES`.
///
/// # Arguments
///
/// * `size` - Requested byte count (`<= 0` clamped to `1`).
/// * `fill_byte` - Initial fill byte (`0..=255`).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for COBOL `ALLOCATE` and `cob_malloc`."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_alloc(size: i64, fill_byte: i32) -> *mut u8 {
    if size <= 0 || size > MAX_HEAP_ALLOC_BYTES {
        with_global_runtime(|rt| rt.record_exception("EC-STORAGE-NOT-ALLOC"));
        return core::ptr::null_mut();
    }
    let alloc_len = usize::try_from(size).unwrap_or(1);
    let [fill, _, _, _] = fill_byte.clamp(0, 255).to_le_bytes();
    let ptr = alloc_aligned_chunks(alloc_len, fill);
    with_global_runtime(|rt| {
        rt.exceptions_mut().clear_last_exception();
        rt.heap_mut().record(ptr as usize, alloc_len);
    });
    ptr
}

/// Allocates `size.max(1)` bytes and initializes them from `(pat_ptr, pat_len)` (`INITIALIZED TO expr`).
///
/// When `pad_byte >= 0`, copies `pat[..min(pat_len, alloc_len)]` once and pads remaining bytes with
/// `pad_byte as u8`. When `pad_byte < 0`, repeats `pat` cyclically across `0..alloc_len` (`ALL "Z"`).
///
/// # Arguments
///
/// * `size` - Requested byte count (`<= 0` clamped to `1`).
/// * `pat_ptr` - Source pattern byte pointer (may be null when `pat_len == 0`).
/// * `pat_len` - Source pattern byte length.
/// * `pad_byte` - Non-negative padding byte (`0..=255`), or negative (`-1`) for cyclic `ALL` repeat.
///
/// # Safety
///
/// When `pat_len > 0` and `!pat_ptr.is_null()`, `pat_ptr` must reference `pat_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited `ALLOCATE ... CHARACTERS INITIALIZED TO` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_alloc_fill_pattern(
    size: i64,
    pat_ptr: *const u8,
    pat_len: usize,
    pad_byte: i32,
) -> *mut u8 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(pat) =
        (unsafe { read_raw_slice(pat_ptr, pat_len, "coblang_rt_alloc_fill_pattern", "pat_ptr") })
    else {
        return core::ptr::null_mut();
    };
    let default_fill = if pad_byte >= 0 { pad_byte } else { 0 };
    let ptr = coblang_rt_alloc(size, default_fill);
    if ptr.is_null() || pat.is_empty() {
        return ptr;
    }
    let alloc_len = usize::try_from(size.max(1)).unwrap_or(1);
    // SAFETY: `ptr` was freshly allocated by `coblang_rt_alloc` with `alloc_len` writable bytes.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr, alloc_len) };
    if pad_byte >= 0 {
        for (d, &s) in dst.iter_mut().zip(pat.iter()) {
            *d = s;
        }
    } else {
        for (d, &s) in dst.iter_mut().zip(pat.iter().cycle()) {
            *d = s;
        }
    }
    ptr
}

/// Releases a heap block previously allocated via [`coblang_rt_alloc`] or [`cob_malloc`].
///
/// Passing a null pointer is a safe ISO 2023 no-op returning `0`. Passing an untracked non-null
/// pointer records `"EC-STORAGE-NOT-ALLOC"` and returns `1` without deallocating.
///
/// # Arguments
///
/// * `ptr` - Heap block pointer to release, or null.
///
/// # Safety
///
/// If `ptr` matches an active allocation tracked by [`coblang_rt_core::heap::HeapTracker`], no
/// live references to that block may exist after this call.
#[expect(
    unsafe_code,
    reason = "Audited heap deallocation matching tracked `HeapTracker` layout."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_free(ptr: *mut u8) -> i32 {
    if ptr.is_null() {
        return 0;
    }
    let taken = with_global_runtime(|rt| rt.heap_mut().take(ptr as usize));
    let Some(alloc_len) = taken else {
        with_global_runtime(|rt| rt.record_exception("EC-STORAGE-NOT-ALLOC"));
        return 1;
    };
    // SAFETY: `(ptr, alloc_len)` was recorded by `coblang_rt_alloc` and removed once via `take`.
    unsafe {
        dealloc_aligned_chunks(ptr.cast::<c_void>(), alloc_len);
    }
    0
}

/// Releases all remaining tracked `ALLOCATE`, `cob_malloc`, and `IS EXTERNAL` blocks during `cob_tidy`
/// or `STOP RUN`, running registered `CBL_EXIT_PROC` callbacks first.
pub(crate) fn free_all_tracked_heap_blocks() {
    crate::cob_lifecycle_abi::run_registered_exit_procs_once();
    let remaining = with_global_runtime(|rt| rt.heap_mut().drain_all());
    for (addr, alloc_len) in remaining {
        #[expect(
            unsafe_code,
            reason = "Audited `cob_tidy` teardown of live `HeapTracker` allocations."
        )]
        // SAFETY: `(addr, alloc_len)` was allocated via `alloc_aligned_chunks` and drained once.
        unsafe {
            dealloc_aligned_chunks(addr as *mut c_void, alloc_len);
        }
    }
    crate::cob_lifecycle_abi::try_intercept_stop_run_or_fatal(None);
}

/// Clean-room `libcob`-compatible zero-initialized heap allocator (`cob_malloc`).
///
/// # Arguments
///
/// * `size` - Byte count to allocate.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `cob_malloc` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn cob_malloc(size: usize) -> *mut c_void {
    let sz_i64 = i64::try_from(size.max(1)).unwrap_or(i64::MAX);
    coblang_rt_alloc(sz_i64, 0).cast::<c_void>()
}

/// Clean-room `libcob`-compatible heap deallocator (`cob_free`).
///
/// # Arguments
///
/// * `ptr` - Pointer returned by [`cob_malloc`], or null.
///
/// # Safety
///
/// Must uphold the pointer validity contract of [`coblang_rt_free`].
#[expect(
    unsafe_code,
    reason = "Audited clean-room `cob_free` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cob_free(ptr: *mut c_void) {
    // SAFETY: Forwarded directly from caller's `cob_free` preconditions.
    let _ignored = unsafe { coblang_rt_free(ptr.cast::<u8>()) };
}

/// Returns `true` when `ptr` is null or exceeds WebAssembly linear memory bounds.
///
/// # Arguments
///
/// * `ptr` - Candidate `BASED`/`LINKAGE` address.
#[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
#[inline]
fn is_null_or_wasm_oob(ptr: *const u8) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        ptr.is_null()
            || (ptr as usize) >= core::arch::wasm32::memory_size::<0>().saturating_mul(65_536)
    }
    #[cfg(target_arch = "wasm64")]
    {
        ptr.is_null()
            || (ptr as usize) >= core::arch::wasm64::memory_size::<0>().saturating_mul(65_536)
    }
}

/// Returns `true` when `ptr` is null on native targets.
///
/// # Arguments
///
/// * `ptr` - Candidate `BASED`/`LINKAGE` address.
#[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
#[inline]
const fn is_null_or_wasm_oob(ptr: *const u8) -> bool {
    ptr.is_null()
}

/// Validates that a `BASED` or `LINKAGE` base pointer `ptr` is non-null before dereference (`EC-DATA-PTR-NULL`).
///
/// Returns `0` when `ptr` is non-null, `1` when `ptr` is null (after printing diagnostic and running `cob_tidy`),
/// or `-1` if metadata slice pointers are invalid.
///
/// # Arguments
///
/// * `ptr` - Candidate base pointer to dereference.
/// * `loc_ptr` - UTF-8 `file:line` location bytes.
/// * `loc_len` - Byte length of `loc_ptr`.
/// * `root_ptr` - UTF-8 `01`/`77` root item name bytes.
/// * `root_len` - Byte length of `root_ptr`.
/// * `item_ptr` - UTF-8 accessed item name bytes.
/// * `item_len` - Byte length of `item_ptr`.
///
/// # Safety
///
/// Non-empty `(loc_ptr, loc_len)`, `(root_ptr, root_len)`, and `(item_ptr, item_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited `BASED`/`LINKAGE` null-dereference guard C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_check_based(
    ptr: *const u8,
    loc_ptr: *const u8,
    loc_len: usize,
    root_ptr: *const u8,
    root_len: usize,
    item_ptr: *const u8,
    item_len: usize,
) -> i32 {
    if !is_null_or_wasm_oob(ptr) {
        let pending_addr = PENDING_X91_FSTAT_ADDR.load(Ordering::Relaxed);
        if pending_addr != 0 && (ptr as usize) == pending_addr {
            poll_armed_x91_bad_char_fstat();
        }
        return 0;
    }
    // SAFETY: Forwarded from caller preconditions.
    let Ok(loc_b) = (unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_check_based", "loc") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(root_b) =
        (unsafe { read_raw_slice(root_ptr, root_len, "coblang_rt_check_based", "root") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(item_b) =
        (unsafe { read_raw_slice(item_ptr, item_len, "coblang_rt_check_based", "item") })
    else {
        return -1;
    };
    let formatted_loc = String::from_utf8_lossy(loc_b).into_owned();
    crate::cob_lifecycle_abi::record_signal_stmt_location(&formatted_loc);
    let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();

    #[cfg(any(target_arch = "wasm32", target_arch = "wasm64"))]
    if !ptr.is_null() {
        crate::cob_lifecycle_abi::cob_sig_handler(11);
        return 1;
    }

    if crate::rt_pal::rt_env_is_set("COB_SIGNAL_REGIME") {
        #[cfg(any(unix, windows))]
        #[expect(
            unsafe_code,
            reason = "Raises POSIX `SIGSEGV` (`11`) when `COB_SIGNAL_REGIME` governs null `LINKAGE` dereference."
        )]
        {
            unsafe extern "C" {
                /// Delivers POSIX signal `sig` to the calling thread.
                ///
                /// # Arguments
                ///
                /// * `sig` - POSIX signal number (`11` for `SIGSEGV`).
                fn raise(sig: i32) -> i32;
            }
            // SAFETY: `raise(SIGSEGV)` delivers signal `11` to the current thread.
            let _ignored = unsafe { raise(11) };
        }
        #[cfg(target_family = "wasm")]
        {
            let _ignored = crate::cob_gcobol_posix_abi::wasi_c_compat::raise(11);
        }
        if crate::cob_lifecycle_abi::has_pending_wasm_exception_jump() {
            return 1;
        }
    }

    let owner_name = String::from_utf8_lossy(root_b);
    let item_str = String::from_utf8_lossy(item_b);
    let mut stderr_w = crate::cob_lifecycle_abi::HostStderrWriter;
    let _ignored = evaluate_based_pointer(0, &formatted_loc, &owner_name, &item_str, &mut stderr_w);
    crate::fileio_abi::implicit_close_open_files_with_warning(&formatted_loc);
    let reason = owner_name.strip_prefix("L:").map_or_else(
        || {
            if item_str.is_empty() || item_str == owner_name.as_ref() {
                format!("BASED/LINKAGE item '{owner_name}' has NULL address")
            } else {
                format!(
                    "BASED/LINKAGE item '{owner_name}' (accessed by '{item_str}') has NULL address"
                )
            }
        },
        |lk_root| {
            if item_str.is_empty() || item_str == lk_root {
                format!("LINKAGE item '{lk_root}' not passed by caller")
            } else {
                format!("LINKAGE item '{lk_root}' (accessed by '{item_str}') not passed by caller")
            }
        },
    );
    crate::m13_abi::emit_runtime_abort_dump(&reason);
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    with_global_runtime(|rt| {
        rt.record_exception("EC-DATA-PTR-NULL");
        rt.set_return_code(1);
    });
    free_all_tracked_heap_blocks();
    1
}

/// Resolves a subprogram or `ENTRY` name for `SET prog-ptr TO ENTRY / ADDRESS OF PROGRAM`,
/// returning its function address or null (`EC-PROGRAM-NOT-FOUND`) when not found.
///
/// # Arguments
///
/// * `name_ptr` - UTF-8 / ASCII module name bytes.
/// * `name_len` - Byte length of `name_ptr`.
///
/// # Safety
///
/// When `name_len > 0` and `!name_ptr.is_null()`, `name_ptr` must reference `name_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited `SET prog-ptr TO ENTRY` dynamic symbol resolver C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_resolve_entry(
    name_ptr: *const u8,
    name_len: usize,
) -> *const u8 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(raw_bytes) =
        (unsafe { read_raw_slice(name_ptr, name_len, "coblang_rt_resolve_entry", "name_ptr") })
    else {
        return core::ptr::null();
    };
    let nul_cut = raw_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw_bytes.len());
    let name = String::from_utf8_lossy(raw_bytes.get(..nul_cut).unwrap_or(&[]));
    let trimmed = name.trim();
    if trimmed.is_empty() {
        with_global_runtime(|rt| rt.record_exception("EC-PROGRAM-NOT-FOUND"));
        return core::ptr::null();
    }
    crate::cob_lifecycle_abi::ensure_env_preloads_loaded();
    let caller_opt = crate::cob_lifecycle_abi::current_m12_module_id();
    let env_val = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    coblang_dynload::resolve_dynamic_module_for_caller(
        trimmed,
        caller_opt.as_deref(),
        env_val.as_deref(),
    )
    .map_or_else(
        |_| {
            with_global_runtime(|rt| rt.record_exception("EC-PROGRAM-NOT-FOUND"));
            core::ptr::null()
        },
        coblang_dynload::ResolvedEntrySymbol::c_callable_fn_ptr,
    )
}

/// Resolves or creates a run-unit shared `IS EXTERNAL` storage segment identified by `(name_ptr, name_len)`.
///
/// On first lookup in the run unit, allocates `size.max(1)` 16-byte-aligned bytes initialized from
/// `(init_ptr, init_len)` (zero-padding any remainder). Subsequent lookups across modules validate
/// size compatibility (`warning` when smaller, `error` + exit `1` when larger) and return the shared base pointer.
///
/// # Arguments
///
/// * `name_ptr` - Canonical or explicit `AS` segment name bytes.
/// * `name_len` - Byte length of `name_ptr`.
/// * `size` - Required segment byte size (`<= 0` clamped to `1`).
/// * `init_ptr` - Initial template bytes for first-time allocation (may be null when `init_len == 0`).
/// * `init_len` - Byte length of `init_ptr`.
///
/// # Safety
///
/// Non-empty `(name_ptr, name_len)` and `(init_ptr, init_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited `IS EXTERNAL` shared storage resolver C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_resolve_external(
    name_ptr: *const u8,
    name_len: usize,
    size: i64,
    init_ptr: *const u8,
    init_len: usize,
) -> *mut u8 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(raw_name) = (unsafe {
        read_raw_slice(
            name_ptr,
            name_len,
            "coblang_rt_resolve_external",
            "name_ptr",
        )
    }) else {
        return core::ptr::null_mut();
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(init_bytes) = (unsafe {
        read_raw_slice(
            init_ptr,
            init_len,
            "coblang_rt_resolve_external",
            "init_ptr",
        )
    }) else {
        return core::ptr::null_mut();
    };
    let (name, explicit_loc) =
        raw_name
            .iter()
            .position(|&b| b == b'\t')
            .map_or((raw_name, None), |tab_idx| {
                (
                    raw_name.get(..tab_idx).unwrap_or(raw_name),
                    raw_name
                        .get(tab_idx + 1..)
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .filter(|s| !s.is_empty()),
                )
            });
    if name.eq_ignore_ascii_case(b"errno") {
        return crate::cob_builtins_abi::hosted_cobol_errno_ptr();
    }
    if size > MAX_HEAP_ALLOC_BYTES {
        return core::ptr::null_mut();
    }
    let alloc_len = usize::try_from(size.max(1)).unwrap_or(1);
    if let Some((existing_addr, existing_size)) =
        with_global_runtime(|rt| rt.heap_mut().lookup_external_entry(name))
    {
        if existing_size != alloc_len {
            let label = String::from_utf8_lossy(name);
            let loc_prefix = explicit_loc
                .or_else(crate::cob_lifecycle_abi::current_runtime_file_line)
                .map_or_else(String::new, |l| format!("{l}: "));
            if existing_size < alloc_len {
                let _ignored = writeln!(
                    crate::cob_lifecycle_abi::HostStderrWriter,
                    "libcob: {loc_prefix}error: EXTERNAL item '{label}' previously allocated with size {existing_size}, requested size is {alloc_len}"
                );
                let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
                if crate::cob_lifecycle_abi::should_exit_on_unhandled_call_error() {
                    crate::exit_process_flushing_coverage(1);
                }
                return core::ptr::null_mut();
            }
            if !crate::rt_pal::rt_env_is_set("COB_DISABLE_WARNINGS") {
                let _ignored = writeln!(
                    crate::cob_lifecycle_abi::HostStderrWriter,
                    "libcob: {loc_prefix}warning: EXTERNAL item '{label}' previously allocated with size {existing_size}, requested size is {alloc_len}"
                );
                let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            }
        }
        return existing_addr as *mut u8;
    }
    let ptr = alloc_aligned_chunks(alloc_len, 0);
    // SAFETY: `ptr` owns `alloc_len` freshly allocated writable bytes.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr, alloc_len) };
    for (d, &s) in dst.iter_mut().zip(init_bytes.iter()) {
        *d = s;
    }
    with_global_runtime(|rt| {
        rt.heap_mut()
            .record_external(name.to_vec(), ptr as usize, alloc_len);
    });
    ptr
}

/// Reallocates an ISO-2014 `OCCURS DYNAMIC` heap buffer from `old_cap` to `new_cap` elements of `elem_len` bytes.
///
/// Preserves `min(old_cap, new_cap)` prefix elements and initializes newly grown elements from `proto` (or `' '`).
///
/// # Arguments
///
/// * `old_ptr` - Previous heap buffer pointer (may be null).
/// * `old_cap` - Previous active element count.
/// * `new_cap` - Target active element count (`>= 0`).
/// * `elem_len` - Single-element byte length (`>= 1`).
/// * `proto` - Prototype 1-element initializer slice (empty when default space-fill applies).
///
/// # Safety
///
/// When `!old_ptr.is_null()`, `old_ptr` must have been allocated by [`coblang_rt_alloc`] with at least `old_cap * elem_len` bytes.
#[expect(
    unsafe_code,
    reason = "Audited heap buffer growth/shrink helper for ISO-2014 `OCCURS DYNAMIC` tables."
)]
unsafe fn dyntbl_realloc_elements(
    old_ptr: *mut u8,
    old_cap: usize,
    new_cap: usize,
    elem_len: usize,
    proto: &[u8],
) -> *mut u8 {
    if new_cap == 0 {
        if !old_ptr.is_null() {
            // SAFETY: Forwarded from caller precondition on `old_ptr`.
            let _ignored = unsafe { coblang_rt_free(old_ptr) };
        }
        return core::ptr::null_mut();
    }
    let new_bytes = new_cap.saturating_mul(elem_len).max(1);
    let new_bytes_i64 = i64::try_from(new_bytes).unwrap_or(i64::MAX);
    let new_ptr = coblang_rt_alloc(new_bytes_i64, i32::from(b' '));
    if new_ptr.is_null() {
        return old_ptr;
    }
    // SAFETY: `new_ptr` owns `new_bytes` writable bytes.
    let dst_all = unsafe { core::slice::from_raw_parts_mut(new_ptr, new_bytes) };
    let copy_elems = old_cap.min(new_cap);
    let copy_bytes = copy_elems.saturating_mul(elem_len);
    if !old_ptr.is_null() && copy_bytes > 0 {
        // SAFETY: `old_ptr` owns `old_cap * elem_len >= copy_bytes` readable bytes.
        let src_old = unsafe { core::slice::from_raw_parts(old_ptr, copy_bytes) };
        for (dst_byte, &src_byte) in dst_all.iter_mut().zip(src_old) {
            *dst_byte = src_byte;
        }
    }
    if !proto.is_empty() && new_cap > copy_elems {
        for cell in dst_all.chunks_mut(elem_len).skip(copy_elems) {
            for (d, &s) in cell.iter_mut().zip(proto.iter()) {
                *d = s;
            }
        }
    }
    if !old_ptr.is_null() {
        // SAFETY: `old_ptr` is no longer referenced after copying its prefix into `new_ptr`.
        let _ignored = unsafe { coblang_rt_free(old_ptr) };
    }
    new_ptr
}

/// Manages ISO/IEC 1989:2014 `OCCURS DYNAMIC` heap-backed table descriptors (`init`, `read`, `write` auto-expand,
/// `SET cap TO n`, `SET tbl UP/DOWN BY n`, `FREE tbl`, and whole-table `MOVE`/`READ INTO` resizing).
///
/// # Arguments
///
/// * `op_and_elem` - Packed `((elem_len as i64) << 8) | (op_code & 0xFF)` (`op_code`: `0` init, `1` read, `2` write, `3` set, `4` step, `5` free, `6` whole-write).
/// * `handle_slot` - Pointer to the table's 8-byte `*mut u8` heap pointer slot.
/// * `cap_slot` - Pointer to the table's 8-byte native `i64` capacity data item.
/// * `arg_val` - 1-based subscript (`op 1..2`), target capacity (`op 3`), signed delta (`op 4`), or source byte length (`op 6`).
/// * `bounds_packed` - Packed `((max_to as i64) << 32) | (min_from as i64 & 0xFFFF_FFFF)` (`max_to == 0` means unbounded).
/// * `proto_ptr` - Optional 1-element `INITIALIZED` prototype byte slice pointer (null when `proto_len == 0`).
/// * `proto_len` - Byte length of `proto_ptr`.
///
/// # Safety
///
/// `handle_slot` must reference a valid `*mut u8` slot, `cap_slot` must reference 8 writable bytes, and
/// non-empty `(proto_ptr, proto_len)` must reference `proto_len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited ISO-2014 `OCCURS DYNAMIC` table lifecycle and subscript C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_dyntbl_control(
    op_and_elem: i64,
    handle_slot: *mut *mut u8,
    cap_slot: *mut u8,
    arg_val: i64,
    bounds_packed: i64,
    proto_ptr: *const u8,
    proto_len: i64,
) -> *mut u8 {
    use coblang_rt_core::exceptions::ExceptionCode;

    if handle_slot.is_null() || cap_slot.is_null() {
        return core::ptr::null_mut();
    }
    let plen = usize::try_from(proto_len.max(0)).unwrap_or(0);
    // SAFETY: Forwarded from caller preconditions.
    let proto = unsafe { read_raw_slice(proto_ptr, plen, "coblang_rt_dyntbl_control", "proto") }
        .unwrap_or(&[]);
    let op = (op_and_elem & 0xFF) as i32;
    let elem_len = usize::try_from(op_and_elem >> 8).unwrap_or(1).max(1);
    let min_from = bounds_packed & 0xFFFF_FFFF;
    let max_to = (bounds_packed >> 32) & 0xFFFF_FFFF;
    // SAFETY: `handle_slot` and 8-byte `cap_slot` are valid per caller contract.
    let mut cur_ptr = unsafe { *handle_slot };
    // SAFETY: `cap_slot` references an 8-byte `i64` storage item.
    let cur_cap_i64 = unsafe { core::ptr::read_unaligned(cap_slot.cast::<i64>()) }.max(0);
    let cur_cap = usize::try_from(cur_cap_i64).unwrap_or(0);
    let raise_ec = |ec: ExceptionCode| {
        // SAFETY: Null/0 location & statement pointers are explicitly accepted by `coblang_rt_m13_raise`.
        let _ignored = unsafe {
            crate::m13_abi::coblang_rt_m13_raise(
                i32::from(ec.to_abi_id()),
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
            )
        };
    };

    match op {
        0 | 5 => {
            let target = usize::try_from(min_from.max(0)).unwrap_or(0);
            // SAFETY: `cur_ptr` is owned by `handle_slot` (`old_cap = 0` discards old contents on init/free).
            cur_ptr = unsafe { dyntbl_realloc_elements(cur_ptr, 0, target, elem_len, proto) };
            // SAFETY: Caller guarantees writable slots.
            unsafe {
                *handle_slot = cur_ptr;
                core::ptr::write_unaligned(cap_slot.cast::<i64>(), min_from.max(0));
            }
            cur_ptr
        }
        1 => {
            if arg_val < 1 || arg_val > cur_cap_i64 || cur_ptr.is_null() {
                raise_ec(ExceptionCode::EcBoundSubscript);
                return coblang_rt_alloc(i64::try_from(elem_len).unwrap_or(1), i32::from(b' '));
            }
            let off = usize::try_from(arg_val - 1)
                .unwrap_or(0)
                .saturating_mul(elem_len);
            // SAFETY: `1 <= arg_val <= cur_cap` guarantees `off + elem_len <= cur_cap * elem_len`.
            unsafe { cur_ptr.add(off) }
        }
        2 => {
            if arg_val < 1 {
                raise_ec(ExceptionCode::EcBoundSubscript);
                return coblang_rt_alloc(i64::try_from(elem_len).unwrap_or(1), i32::from(b' '));
            }
            if max_to > 0 && arg_val > max_to {
                raise_ec(ExceptionCode::EcBoundTableLimit);
                return coblang_rt_alloc(i64::try_from(elem_len).unwrap_or(1), i32::from(b' '));
            }
            if arg_val > cur_cap_i64 {
                let target = usize::try_from(arg_val).unwrap_or(cur_cap);
                // SAFETY: `cur_ptr` owns `cur_cap * elem_len` tracked bytes.
                cur_ptr =
                    unsafe { dyntbl_realloc_elements(cur_ptr, cur_cap, target, elem_len, proto) };
                // SAFETY: Caller guarantees writable slots.
                unsafe {
                    *handle_slot = cur_ptr;
                    core::ptr::write_unaligned(cap_slot.cast::<i64>(), arg_val);
                }
            }
            let off = usize::try_from(arg_val - 1)
                .unwrap_or(0)
                .saturating_mul(elem_len);
            // SAFETY: `cur_ptr` has at least `arg_val * elem_len` bytes.
            unsafe { cur_ptr.add(off) }
        }
        _ => {
            // SAFETY: Forwarded from `coblang_rt_dyntbl_control` caller preconditions.
            unsafe {
                dyntbl_apply_explicit_or_whole_resize(
                    (op, elem_len, arg_val),
                    (handle_slot, cap_slot),
                    (cur_ptr, cur_cap, cur_cap_i64),
                    (min_from, max_to),
                    proto,
                )
            }
        }
    }
}

/// Applies explicit `SET` resize (`op 3 | 4`) or whole-table write resize (`op 6`) on a dynamic-capacity table.
///
/// # Arguments
///
/// * `op_meta` - `(op, elem_len, arg_val)` tuple.
/// * `slots` - `(handle_slot, cap_slot)` writable descriptor pointers.
/// * `cur_state` - `(cur_ptr, cur_cap, cur_cap_i64)` active table buffer state.
/// * `bounds` - `(min_from, max_to)` capacity limits.
/// * `proto` - Prototype 1-element initializer slice.
///
/// # Safety
///
/// `handle_slot`, `cap_slot`, and `cur_ptr` must satisfy [`coblang_rt_dyntbl_control`]'s preconditions.
#[expect(
    unsafe_code,
    reason = "Audited helper for ISO-2014 `OCCURS DYNAMIC` `SET` and whole-table resize operations."
)]
unsafe fn dyntbl_apply_explicit_or_whole_resize(
    op_meta: (i32, usize, i64),
    slots: (*mut *mut u8, *mut u8),
    cur_state: (*mut u8, usize, i64),
    bounds: (i64, i64),
    proto: &[u8],
) -> *mut u8 {
    use coblang_rt_core::exceptions::ExceptionCode;

    let (op, elem_len, arg_val) = op_meta;
    let (handle_slot, cap_slot) = slots;
    let (mut cur_ptr, cur_cap, cur_cap_i64) = cur_state;
    let (min_from, max_to) = bounds;
    let raise_limit = || {
        // SAFETY: Null/0 location & statement pointers are accepted by `coblang_rt_m13_raise`.
        let _ignored = unsafe {
            crate::m13_abi::coblang_rt_m13_raise(
                i32::from(ExceptionCode::EcBoundTableLimit.to_abi_id()),
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
            )
        };
    };
    if matches!(op, 3 | 4) {
        let new_cap_i64 = if op == 4 {
            cur_cap_i64.saturating_add(arg_val)
        } else {
            arg_val
        };
        if new_cap_i64 < min_from || (max_to > 0 && new_cap_i64 > max_to) {
            raise_limit();
            return cur_ptr;
        }
        let target = usize::try_from(new_cap_i64).unwrap_or(0);
        // SAFETY: `cur_ptr` owns `cur_cap * elem_len` tracked bytes.
        cur_ptr = unsafe { dyntbl_realloc_elements(cur_ptr, cur_cap, target, elem_len, proto) };
        // SAFETY: Caller guarantees writable slots.
        unsafe {
            *handle_slot = cur_ptr;
            core::ptr::write_unaligned(cap_slot.cast::<i64>(), new_cap_i64);
        }
        return cur_ptr;
    }
    let elem_i64 = i64::try_from(elem_len).unwrap_or(1);
    let mut needed = if arg_val <= 0 {
        min_from
    } else {
        ((arg_val + elem_i64 - 1) / elem_i64).max(min_from)
    };
    if max_to > 0 && needed > max_to {
        raise_limit();
        needed = max_to;
    }
    let target = usize::try_from(needed).unwrap_or(0);
    // SAFETY: `cur_ptr` owns `cur_cap * elem_len` tracked bytes.
    cur_ptr = unsafe { dyntbl_realloc_elements(cur_ptr, 0, target, elem_len, proto) };
    // SAFETY: Caller guarantees writable slots.
    unsafe {
        *handle_slot = cur_ptr;
        core::ptr::write_unaligned(cap_slot.cast::<i64>(), needed);
    }
    if cur_ptr.is_null() {
        coblang_rt_alloc(i64::try_from(elem_len).unwrap_or(1), i32::from(b' '))
    } else {
        cur_ptr
    }
}
