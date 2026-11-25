//! Audited clean-room C-ABI entrypoints for Milestone M11 (`ALLOCATE`, `FREE`, `BASED`/`LINKAGE`
//! null-dereference checks, `SET prog-ptr TO ENTRY`, `cob_malloc`, and `cob_free`).

use std::ffi::c_void;
use std::io::{self, Write as _};
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicUsize, Ordering};

use coblang_dynload::resolve_and_load_module;
use coblang_rt_core::{field_ops::evaluate_based_pointer, with_global_runtime};

use crate::{build_module_search_dirs, read_raw_slice, with_loaded_modules};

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
pub(crate) fn arm_x91_bad_char_fstat(fstat_addr: usize, fd: i32, init_off: i64) {
    PENDING_X91_FD.store(fd, Ordering::SeqCst);
    PENDING_X91_INIT_OFF.store(init_off, Ordering::SeqCst);
    PENDING_X91_FSTAT_ADDR.store(fstat_addr, Ordering::SeqCst);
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
    if size > MAX_HEAP_ALLOC_BYTES {
        return core::ptr::null_mut();
    }
    let alloc_len = usize::try_from(size.max(1)).unwrap_or(1);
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
    let sz_i64 = i64::try_from(size).unwrap_or(i64::MAX);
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
    let _ = unsafe { coblang_rt_free(ptr.cast::<u8>()) };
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
    if !ptr.is_null() {
        let pending_addr = PENDING_X91_FSTAT_ADDR.load(Ordering::Relaxed);
        if pending_addr != 0 && (ptr as usize) == pending_addr {
            let fd = PENDING_X91_FD.load(Ordering::SeqCst);
            let init_off = PENDING_X91_INIT_OFF.load(Ordering::SeqCst);
            #[expect(
                unsafe_code,
                reason = "Queries `lseek(fd, 0, SEEK_CUR)` to detect completion of `READ` on malformed `LS_NULLS` line."
            )]
            let cur_off = {
                unsafe extern "C" {
                    /// Queries or repositions open file descriptor `fd`.
                    ///
                    /// # Arguments
                    ///
                    /// * `fd` - Open POSIX file descriptor.
                    /// * `offset` - Byte offset relative to `whence`.
                    /// * `whence` - `SEEK_SET` (`0`), `SEEK_CUR` (`1`), or `SEEK_END` (`2`).
                    fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
                }
                // SAFETY: `fd` is an open file descriptor (or returns `-1` cleanly if closed).
                unsafe { lseek(fd, 0, 1) }
            };
            if cur_off > init_off || cur_off < 0 {
                PENDING_X91_FSTAT_ADDR.store(0, Ordering::SeqCst);
                // SAFETY: `pending_addr` is a registered 2-byte `FILE STATUS` buffer.
                unsafe {
                    let dst = core::slice::from_raw_parts_mut(ptr.cast_mut(), 2);
                    dst.copy_from_slice(b"71");
                }
            }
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
    let _ = io::stdout().flush();

    if std::env::var_os("COB_SIGNAL_REGIME").is_some() {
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
            let _ = unsafe { raise(11) };
        }
    }

    let _ = evaluate_based_pointer(
        0,
        &formatted_loc,
        &String::from_utf8_lossy(root_b),
        &String::from_utf8_lossy(item_b),
        &mut io::stderr(),
    );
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
    let env_val = std::env::var("COB_LIBRARY_PATH").ok();
    if let Ok(entry) = coblang_dynload::resolve_dynamic_module_for_caller(
        trimmed,
        caller_opt.as_deref(),
        env_val.as_deref(),
    ) {
        return entry.c_callable_fn_ptr();
    }
    let dirs = build_module_search_dirs(env_val.as_deref());
    let Ok((handle, entry)) = resolve_and_load_module(trimmed, &dirs) else {
        with_global_runtime(|rt| rt.record_exception("EC-PROGRAM-NOT-FOUND"));
        return core::ptr::null();
    };
    let fn_ptr = entry.c_callable_fn_ptr();
    with_loaded_modules(|cache| cache.push(handle));
    fn_ptr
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
    let (name, explicit_loc) = if let Some(tab_idx) = raw_name.iter().position(|&b| b == b'\t') {
        (
            raw_name.get(..tab_idx).unwrap_or(raw_name),
            raw_name
                .get(tab_idx + 1..)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .filter(|s| !s.is_empty()),
        )
    } else {
        (raw_name, None)
    };
    if name.eq_ignore_ascii_case(b"errno") {
        return crate::cob_gcobol_posix_abi::hosted_errno_ptr().cast::<u8>();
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
                let _ = writeln!(
                    io::stderr(),
                    "libcob: {loc_prefix}error: EXTERNAL item '{label}' previously allocated with size {existing_size}, requested size is {alloc_len}"
                );
                let _ = io::stderr().flush();
                if crate::cob_lifecycle_abi::should_exit_on_unhandled_call_error() {
                    std::process::exit(1);
                }
                return core::ptr::null_mut();
            }
            if std::env::var_os("COB_DISABLE_WARNINGS").is_none() {
                let _ = writeln!(
                    io::stderr(),
                    "libcob: {loc_prefix}warning: EXTERNAL item '{label}' previously allocated with size {existing_size}, requested size is {alloc_len}"
                );
                let _ = io::stderr().flush();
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

#[cfg(test)]
/// Unit tests covering `X"91"` status `71` arming, `COB_SIGNAL_REGIME` null-check signal delivery,
/// `coblang_rt_resolve_entry` NUL/in-binary paths, and `coblang_rt_resolve_external` size checks.
mod track_10g_tests {
    use super::*;
    use std::io::Read;

    #[expect(
        unsafe_code,
        reason = "POSIX `signal` FFI declaration for child-process test."
    )]
    // SAFETY: Standard POSIX `signal(3)` C-ABI signature.
    unsafe extern "C" {
        /// Sets signal disposition in forked child.
        ///
        /// # Arguments
        ///
        /// * `sig` - Signal number.
        /// * `handler` - Disposition (`1` = `SIG_IGN`).
        fn signal(sig: i32, handler: usize) -> usize;
    }

    /// Sample in-binary COBOL entrypoint for `coblang_rt_resolve_entry` coverage.
    extern "C" fn sample_entry_fn() -> i32 {
        0
    }

    /// Exercises `arm_x91_bad_char_fstat` and `coblang_rt_check_based` offset branches.
    #[test]
    #[expect(
        unsafe_code,
        reason = "Exercises C-ABI `coblang_rt_check_based` in unit test."
    )]
    fn check_based_x91_status_offset_branches() -> io::Result<()> {
        let mut st_buf = *b"00";
        let other_buf = *b"00";
        let tmp_path = std::env::temp_dir().join("coblang_m11_x91_cov.dat");
        std::fs::write(&tmp_path, b"ABCD\n")?;
        let mut f = std::fs::File::open(&tmp_path)?;
        let raw_fd = {
            use std::os::fd::AsRawFd;
            f.as_raw_fd()
        };
        arm_x91_bad_char_fstat((&raw mut st_buf) as usize, raw_fd, 0);
        // SAFETY: Valid non-null pointers.
        assert_eq!(
            unsafe {
                coblang_rt_check_based(
                    (&raw const other_buf).cast::<u8>(),
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                )
            },
            0
        );
        // SAFETY: Valid 2-byte `st_buf`.
        assert_eq!(
            unsafe {
                coblang_rt_check_based(
                    (&raw const st_buf).cast::<u8>(),
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                )
            },
            0
        );
        assert_eq!(&st_buf, b"00");
        let mut one = [0_u8; 1];
        let _ = f.read(&mut one)?;
        // SAFETY: Valid 2-byte `st_buf`.
        assert_eq!(
            unsafe {
                coblang_rt_check_based(
                    (&raw const st_buf).cast::<u8>(),
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                )
            },
            0
        );
        assert_eq!(&st_buf, b"71");
        let _ = std::fs::remove_file(&tmp_path);

        st_buf = *b"00";
        arm_x91_bad_char_fstat((&raw mut st_buf) as usize, -1, 0);
        // SAFETY: Valid 2-byte `st_buf`.
        let _ = unsafe {
            coblang_rt_check_based(
                (&raw const st_buf).cast::<u8>(),
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
            )
        };
        assert_eq!(&st_buf, b"71");
        Ok(())
    }

    /// Exercises `COB_SIGNAL_REGIME` `raise(SIGSEGV)` inside a forked child process.
    #[test]
    #[expect(
        unsafe_code,
        reason = "Exercises forked `COB_SIGNAL_REGIME` path in unit test."
    )]
    fn check_based_signal_regime_child_branch() {
        let pid = crate::cob_gcobol_posix_abi::posix_fork_flushed();
        if pid == 0 {
            // SAFETY: Single-threaded child process before `_exit`.
            unsafe {
                std::env::set_var("COB_SIGNAL_REGIME", "0");
            }
            crate::cob_lifecycle_abi::with_c_abi_state(|st| {
                st.stop_run_exit_enabled = false;
            });
            // SAFETY: Child process immediately exits after exercising `raise(11)`.
            unsafe {
                let _ = signal(11, 1);
                let rc = coblang_rt_check_based(
                    core::ptr::null(),
                    b"t.cob:4".as_ptr(),
                    7,
                    b"R".as_ptr(),
                    1,
                    b"I".as_ptr(),
                    1,
                );
                crate::cob_gcobol_posix_abi::posix_exit(rc);
            }
        } else if pid > 0 {
            let _ = crate::cob_gcobol_posix_abi::posix_waitpid_status(pid);
        }
    }

    /// Exercises `coblang_rt_resolve_entry` and `coblang_rt_resolve_external` `errno` and size-mismatch paths.
    #[test]
    #[expect(
        unsafe_code,
        reason = "Exercises C-ABI `coblang_rt_resolve_entry` / `external` in unit test."
    )]
    fn resolve_entry_and_external_size_mismatch_branches() {
        coblang_dynload::register_in_binary_module(
            "M11_INBIN_COV",
            coblang_dynload::ResolvedEntrySymbol::from_fn(sample_entry_fn),
        );
        // SAFETY: Valid byte slice with embedded NUL.
        let p_inbin = unsafe { coblang_rt_resolve_entry(b"M11_INBIN_COV\0EXTRA".as_ptr(), 19) };
        assert!(!p_inbin.is_null());

        // SAFETY: Valid `"errno"` slice.
        let p_errno = unsafe {
            coblang_rt_resolve_external(b"errno\tt.cob:1".as_ptr(), 13, 4, core::ptr::null(), 0)
        };
        assert_eq!(
            p_errno,
            crate::cob_gcobol_posix_abi::hosted_errno_ptr().cast::<u8>()
        );

        let init = *b"12345678";
        // SAFETY: Valid name and 8-byte initializer.
        let p1 = unsafe {
            coblang_rt_resolve_external(b"M11_EXT_SZ\t".as_ptr(), 11, 8, init.as_ptr(), 8)
        };
        assert!(!p1.is_null());
        // SAFETY: Valid name slice.
        let p_small = unsafe {
            coblang_rt_resolve_external(
                b"M11_EXT_SZ\ta.cob:9".as_ptr(),
                18,
                4,
                core::ptr::null(),
                0,
            )
        };
        assert_eq!(p_small, p1);
        crate::cob_lifecycle_abi::with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
        });
        // SAFETY: Valid name slice.
        let p_big = unsafe {
            coblang_rt_resolve_external(
                b"M11_EXT_SZ\ta.cob:10".as_ptr(),
                19,
                16,
                core::ptr::null(),
                0,
            )
        };
        assert!(p_big.is_null());

        let pid = crate::cob_gcobol_posix_abi::posix_fork_flushed();
        if pid == 0 {
            crate::cob_lifecycle_abi::with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            // SAFETY: Valid name slice; child exits with status `1`.
            unsafe {
                let _ = coblang_rt_resolve_external(
                    b"M11_EXT_SZ".as_ptr(),
                    10,
                    16,
                    core::ptr::null(),
                    0,
                );
            }
            crate::cob_gcobol_posix_abi::posix_exit(0);
        } else if pid > 0 {
            assert_eq!(crate::cob_gcobol_posix_abi::posix_waitpid_status(pid), 1);
        }
        crate::cob_lifecycle_abi::with_c_abi_state(|st| {
            st.stop_run_exit_enabled = true;
        });
    }
}
