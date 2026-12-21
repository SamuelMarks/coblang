//! WebAssembly guest runtime coverage runner and in-guest `.profraw` serializer.
//!
//! Executes across `wasm32-wasip1`, `wasm32-wasip2`, `wasm32-unknown-unknown`, and
//! `wasm64-unknown-unknown` under Wasmtime to verify 100.00% unit-test coverage of all WebAssembly
//! and WASI platform runtime code paths.
#![cfg_attr(
    target_family = "wasm",
    expect(
        unsafe_code,
        reason = "Exercises C-ABI runtime entrypoints, LLVM instrprof linker sections, and WASI vtable callbacks."
    )
)]

/// Satisfies LLVM `-C instrument-coverage` runtime symbol references when `-Z no-profiler-runtime` is active.
#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub static __llvm_profile_runtime: i32 = 0;

/// Freestanding WASI command entrypoint forwarding `_start` to `wasm_suite::run_entry` on `wasm*-unknown-unknown`.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[unsafe(no_mangle)]
pub extern "C" fn _start() {
    wasm_suite::run_entry();
}

/// Freestanding 128-bit fused-multiply-add stub satisfying `compiler_builtins` under `--no-gc-sections`.
///
/// # Arguments
///
/// * `_out` - Output buffer pointer address.
/// * `_a0` - First operand low 64-bit word.
/// * `_a1` - First operand high 64-bit word.
/// * `_b0` - Second operand low 64-bit word.
/// * `_b1` - Second operand high 64-bit word.
/// * `_c0` - Third operand low 64-bit word.
/// * `_c1` - Third operand high 64-bit word.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[unsafe(no_mangle)]
pub const extern "C" fn fmal(
    _out: usize,
    _a0: u64,
    _a1: u64,
    _b0: u64,
    _b1: u64,
    _c0: u64,
    _c1: u64,
) {
}

/// Freestanding 128-bit round-to-integral stub satisfying `compiler_builtins` under `--no-gc-sections`.
///
/// # Arguments
///
/// * `_out` - Output buffer pointer address.
/// * `_a0` - Operand low 64-bit word.
/// * `_a1` - Operand high 64-bit word.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[unsafe(no_mangle)]
pub const extern "C" fn rintl(_out: usize, _a0: u64, _a1: u64) {}

/// Single-threaded `pthread_detach` stub satisfying `libstd` under `--no-gc-sections` on `wasm32-wasip2`.
///
/// # Arguments
///
/// * `_thread` - Opaque synthetic `pthread_t` handle.
#[cfg(all(target_os = "wasi", target_env = "p2", not(target_feature = "atomics")))]
#[unsafe(no_mangle)]
pub const extern "C" fn pthread_detach(_thread: usize) -> i32 {
    0
}

/// Compatibility `__wasilibc_random` bridge delegating to `wasi-sdk` 25 `getentropy` under `--no-gc-sections` on `wasm32-wasip2`.
///
/// # Arguments
///
/// * `buf` - Destination byte buffer pointer.
/// * `buf_len` - Number of random bytes requested.
///
/// # Safety
///
/// `buf` must be valid for writes of `buf_len` bytes whenever `buf_len > 0`.
#[cfg(all(target_os = "wasi", target_env = "p2"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wasilibc_random(buf: *mut u8, buf_len: usize) -> i32 {
    unsafe extern "C" {
        /// `wasi-libc` entropy fill entrypoint (`<= 256` bytes per call).
        ///
        /// # Arguments
        ///
        /// * `buffer` - Output byte pointer.
        /// * `length` - Chunk byte length (`<= 256`).
        fn getentropy(buffer: *mut u8, length: usize) -> i32;
    }
    let mut offset = 0_usize;
    while offset < buf_len {
        let chunk = (buf_len - offset).min(256);
        // SAFETY: `offset + chunk <= buf_len`, and caller upholds write validity of `buf` for `buf_len` bytes.
        let rc = unsafe { getentropy(buf.add(offset), chunk) };
        if rc != 0 {
            return rc;
        }
        offset += chunk;
    }
    0
}

/// Guest `.profraw` serializer and WebAssembly runtime unit-test suite.
#[cfg(target_family = "wasm")]
pub mod wasm_suite {
    use std::collections::VecDeque;
    use std::ffi::{c_int, c_void};
    use std::io::{BufRead as _, Read as _, SeekFrom, Write as _};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    use coblang_common::{FileLockBatchHint, WasmFeatureProfile, WasmFeatureSet};
    use coblang_dynload::{
        ResolvedEntrySymbol, SymbolVisibilityScope, candidate_library_filenames,
        open_shared_object_global, preload_module_with_scope, process_sandbox,
        register_static_tu_entry, resolve_in_current_process,
    };
    use coblang_fileio::VirtualFsBackend as _;
    use coblang_hir::{
        HirFileAccessMode, HirFileLockMode, HirFileOptionality, HirFileOrganization,
        HirFileSharingMode, HirKeySegment, HirPrintAdvancingMode, HirRecordFormat,
    };
    use coblang_rt::cob_builtins_abi::{
        C_FILEINFO, C_SLEEP, CBL_CHECK_FILE_EXIST, CBL_OC_NANOSLEEP, SYSTEM, dispatch_x91_builtin,
    };
    #[cfg(not(target_os = "unknown"))]
    use coblang_rt::cob_gcobol_posix_abi::{
        COB_POSIX_O_CREAT, COB_POSIX_O_RDONLY, COB_POSIX_O_RDWR, COB_POSIX_O_TRUNC, posix_open,
    };
    use coblang_rt::cob_gcobol_posix_abi::{
        CobPosixStatBuf, HostedStdioKind, hosted_errno_ptr, hosted_stdio_ptr, hosted_tz_globals,
        posix_close, posix_exit, posix_fork_flushed, posix_read, posix_stat, posix_waitpid_status,
        posix_write, wasi_c_compat,
    };
    use coblang_rt::cob_lifecycle_abi::{
        COB_SET_RUNTIME_RESCAN_ENV, COB_SET_RUNTIME_STDERR_FILE, COB_SET_RUNTIME_STDIN_FILE,
        COB_SET_RUNTIME_STDOUT_FILE, HostStderrWriter, HostStdoutWriter, LiveSymbolEntry,
        cob_call_checked_inner, cob_enter_exception_check, cob_resolve, cob_set_runtime_option,
        cob_sig_handler, lookup_live_symbol_name_by_addr, open_stderr_tee_pipe_with,
        start_exception_check_stderr_tee_with, try_read_wasi_redirected_stdin_line,
        with_c_abi_state,
    };
    use coblang_rt::cob_types::{
        COB_TYPE_ALPHANUMERIC, COB_TYPE_NUMERIC_DISPLAY, CobField, CobFieldAttr,
    };
    use coblang_rt::cobol2023_abi::{
        coblang_rt_async_spawn_fn, coblang_rt_async_wait, reset_cobol2023_runtime_state,
    };
    use coblang_rt::fileio_abi::{
        CBL_OC_COMMIT, coblang_rt_file_close, coblang_rt_file_open, coblang_rt_file_read,
        coblang_rt_file_write, coblang_rt_tx_enroll_file, new_os_byte_range_lock_registry,
    };
    use coblang_rt::m11_abi::arm_x91_bad_char_fstat;
    use coblang_rt::m13_abi::{handle_sigterm_request_in_continue_after, is_readable_memory_range};
    use coblang_rt::rt_pal;
    use coblang_rt::screen_abi::{poll_stdin_byte, should_write_live_tty};
    use coblang_rt::wasm_host_abi::{
        feed_virtual_stdin_bytes, hex_encode_rpc_bytes, set_force_memory_vfs_mode,
        set_virtual_stdio_enabled, set_wasm_guest_pid_override, set_wasm_host_spin_limits,
    };
    use coblang_rt::{
        cob_accept, cob_init, cob_tidy, coblang_rt_accept, coblang_rt_check_based,
        coblang_rt_disp_begin, coblang_rt_disp_flush, coblang_rt_disp_push_raw,
        register_wasm_pre_exit_flush_hook,
    };
    use coblang_rt_core::fileio_wire::{
        FileConnectorWireSpec, WireAssignKind, WireConnectorIdentity, append_wire_lock_batch_hint,
        encode_file_connector_spec,
    };
    use coblang_sort::{RecordLengthBounds, SortSessionConfig};

    /// Virtual PID pinned during `.coblang_host_rpc` staging tests.
    const TEST_RPC_PID: u32 = 4242;

    /// Monotonic mirror of `WASM_RPC_REQ_SEQ` for deterministic `.done` pre-staging.
    static NEXT_RPC_SEQ: AtomicU64 = AtomicU64::new(1);

    /// Failure counter incremented if any guest runtime check unexpectedly fails.
    static FAILED_CHECKS: AtomicU32 = AtomicU32::new(0);

    /// Counter for `_coblang_sigterm.req` mock unlink calls on `target_os = "unknown"`.
    #[cfg(target_os = "unknown")]
    static SIGTERM_UNLINK_CALLS: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" {
        /// Start byte of `__llvm_prf_data` section.
        static __start___llvm_prf_data: u8;
        /// Stop byte (one-past-end) of `__llvm_prf_data` section.
        static __stop___llvm_prf_data: u8;
        /// Start byte of `__llvm_prf_cnts` section.
        static __start___llvm_prf_cnts: u8;
        /// Stop byte (one-past-end) of `__llvm_prf_cnts` section.
        static __stop___llvm_prf_cnts: u8;
        /// Start byte of `__llvm_prf_names` section.
        static __start___llvm_prf_names: u8;
        /// Stop byte (one-past-end) of `__llvm_prf_names` section.
        static __stop___llvm_prf_names: u8;
    }

    /// Mock `poll_oneoff` reporting zero ready events (timeout).
    ///
    /// # Arguments
    ///
    /// * `_in_p` - Unused input subscriptions pointer.
    /// * `_out_p` - Unused output events pointer.
    /// * `_nsubs` - Unused subscription count.
    /// * `nev_p` - 32-bit linear-memory address receiving event count `0`.
    ///
    /// # Safety
    ///
    /// `nev_p` must reference 4 writable aligned bytes in linear memory.
    #[cfg(target_os = "unknown")]
    unsafe extern "C" fn mock_poll_timeout(
        _in_p: u32,
        _out_p: u32,
        _nsubs: u32,
        nev_p: u32,
    ) -> i32 {
        // SAFETY: `nev_p` points to `WASI_BOUNCE.scalars[..4]`.
        unsafe {
            *(nev_p as usize as *mut u32) = 0;
        }
        0
    }

    /// Mock `path_unlink_file` failing on the first call and succeeding on the second call.
    ///
    /// # Arguments
    ///
    /// * `_dfd` - Unused directory fd.
    /// * `_p` - Unused path pointer.
    /// * `_l` - Unused path length.
    ///
    /// # Safety
    ///
    /// Safe to invoke with any scalar arguments (no pointer dereference).
    #[cfg(target_os = "unknown")]
    unsafe extern "C" fn mock_unlink_second(_dfd: i32, _p: u32, _l: u32) -> i32 {
        if SIGTERM_UNLINK_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            44
        } else {
            0
        }
    }

    /// Mock `fd_read`/`fd_write` failing with WASI `EBADF` (`8`).
    ///
    /// # Arguments
    ///
    /// * `_fd` - Unused file descriptor.
    /// * `_iovs` - Unused iovec pointer.
    /// * `_len` - Unused iovec count.
    /// * `_out` - Unused byte-count out-pointer.
    ///
    /// # Safety
    ///
    /// Safe to invoke with any scalar arguments (no pointer dereference).
    #[cfg(target_os = "unknown")]
    const unsafe extern "C" fn mock_rw_fail(_fd: i32, _iovs: u32, _len: u32, _out: u32) -> i32 {
        8
    }

    /// Mock `fd_write` writing 0 bytes (`Ok(0)` -> `BrokenPipe`).
    ///
    /// # Arguments
    ///
    /// * `_fd` - Unused file descriptor.
    /// * `_iovs` - Unused iovec pointer.
    /// * `_len` - Unused iovec count.
    /// * `nwritten_p` - 32-bit linear-memory address receiving `0`.
    ///
    /// # Safety
    ///
    /// `nwritten_p` must reference 4 writable aligned bytes in linear memory.
    #[cfg(target_os = "unknown")]
    unsafe extern "C" fn mock_write_zero(_fd: i32, _iovs: u32, _len: u32, nwritten_p: u32) -> i32 {
        // SAFETY: `nwritten_p` points to `WASI_BOUNCE.scalars[..4]`.
        unsafe {
            *(nwritten_p as usize as *mut u32) = 0;
        }
        0
    }

    /// Mock `fd_write` returning WASI `EPIPE` (`64`).
    ///
    /// # Arguments
    ///
    /// * `_fd` - Unused file descriptor.
    /// * `_iovs` - Unused iovec pointer.
    /// * `_len` - Unused iovec count.
    /// * `_nwritten_p` - Unused byte-count out-pointer.
    ///
    /// # Safety
    ///
    /// Safe to invoke with any scalar arguments (no pointer dereference).
    #[cfg(target_os = "unknown")]
    const unsafe extern "C" fn mock_write_epipe(
        _fd: i32,
        _iovs: u32,
        _len: u32,
        _nwritten_p: u32,
    ) -> i32 {
        64
    }

    /// Records a panic-free guest check failure when `!cond`.
    ///
    /// # Arguments
    ///
    /// * `cond` - Expected boolean condition.
    /// * `label` - Diagnostic check identifier.
    fn check(cond: bool, label: &str) {
        if !cond {
            let _ignored = FAILED_CHECKS.fetch_add(1, Ordering::SeqCst);
            let msg = format!("WASM_COV_CHECK_FAILED: {label}\n");
            #[cfg(target_os = "unknown")]
            {
                let _ignored = coblang_rt::wasi_pal::wasi_fd_write_all(2, msg.as_bytes());
            }
            #[cfg(not(target_os = "unknown"))]
            {
                let _ignored = std::io::stderr().write_all(msg.as_bytes());
            }
        }
    }

    /// Sets environment variable `key = val` in the active WASI or freestanding guest environment.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    /// * `val` - Environment variable value.
    fn set_guest_env(key: &str, val: &str) {
        #[cfg(target_os = "unknown")]
        {
            coblang_rt::wasi_pal::set_env(key, val);
        }
        #[cfg(not(target_os = "unknown"))]
        {
            // SAFETY: Single-threaded WASI guest execution.
            unsafe {
                std::env::set_var(key, val);
            }
        }
    }

    /// Removes environment variable `key` from the active WASI or freestanding guest environment.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn unset_guest_env(key: &str) {
        rt_pal::rt_unset_env(key);
    }

    /// Pre-stages `.coblang_host_rpc/req_<pid>_<seq>.done` for the next host RPC call.
    ///
    /// # Arguments
    ///
    /// * `rc` - Simulated integer exit status or child PID.
    /// * `out_bytes` - Simulated captured stdout bytes.
    /// * `err_bytes` - Simulated captured stderr bytes.
    fn stage_next_rpc_done(rc: i32, out_bytes: &[u8], err_bytes: &[u8]) {
        let seq = NEXT_RPC_SEQ.fetch_add(1, Ordering::SeqCst);
        let _ignored = rt_pal::rt_fs_create_dir_all(Path::new(".coblang_host_rpc"));
        let done = format!(".coblang_host_rpc/req_{TEST_RPC_PID}_{seq}.done");
        let body = format!(
            "{rc}\n{}\n{}\n",
            hex_encode_rpc_bytes(out_bytes),
            hex_encode_rpc_bytes(err_bytes)
        );
        let _ignored = rt_pal::rt_fs_write(Path::new(&done), body.as_bytes());
    }

    /// Advances [`NEXT_RPC_SEQ`] by 1 when testing a 0-spin host RPC timeout (`None`).
    fn advance_rpc_seq_for_timeout() {
        let _ignored = NEXT_RPC_SEQ.fetch_add(1, Ordering::SeqCst);
    }

    /// Reads raw bytes between two linker-synthesized section boundary symbols.
    ///
    /// # Arguments
    ///
    /// * `start_ptr` - Section start pointer.
    /// * `stop_ptr` - Section one-past-end pointer.
    fn read_linker_section(start_ptr: *const u8, stop_ptr: *const u8) -> (usize, &'static [u8]) {
        let start = start_ptr.addr();
        let stop = stop_ptr.addr();
        let len = stop.saturating_sub(start);
        // SAFETY: `start_ptr..stop_ptr` spans an initialized static data segment emitted by LLVM.
        let slice = unsafe { core::slice::from_raw_parts(start_ptr, len) };
        (start, slice)
    }

    /// Serializes live in-guest LLVM `instrprof` sections into a v10/v11 `.profraw` byte vector.
    ///
    /// # Arguments
    ///
    /// * `version` - Full 64-bit `instrprof` raw header version word (e.g. `11`).
    #[must_use]
    fn serialize_profraw(version: u64) -> Vec<u8> {
        let (data_start, data_bytes) = read_linker_section(
            &raw const __start___llvm_prf_data,
            &raw const __stop___llvm_prf_data,
        );
        let (cnts_start, cnts_bytes) = read_linker_section(
            &raw const __start___llvm_prf_cnts,
            &raw const __stop___llvm_prf_cnts,
        );
        let (names_start, names_bytes) = read_linker_section(
            &raw const __start___llvm_prf_names,
            &raw const __stop___llvm_prf_names,
        );

        let base_ver = version & 0xffff_ffff;
        let is_64 = size_of::<usize>() == 8;
        let magic: u64 = if is_64 {
            0xff6c_7072_6f66_7281
        } else {
            0xff6c_7072_6f66_5281
        };
        let rec_sz: usize = match (is_64, base_ver >= 11) {
            (true, true) => 72,
            (true, false) => 64,
            (false, true) => 56,
            (false, false) => 48,
        };
        let counter_elem_sz: usize = if (version & (1_u64 << 61)) != 0 { 1 } else { 8 };
        let num_data = (data_bytes.len() / rec_sz) as u64;
        let pad_before_cnts = ((8 - (data_bytes.len() % 8)) % 8) as u64;
        let pad_after_cnts = ((8 - (cnts_bytes.len() % 8)) % 8) as u64;
        let num_counters = (cnts_bytes.len() / counter_elem_sz) as u64;
        let names_size = names_bytes.len() as u64;
        let names_pad = (8 - (names_bytes.len() % 8)) % 8;
        let counters_delta = cnts_start.wrapping_sub(data_start) as u64;
        let names_delta = names_start as u64;

        let mut header_words = Vec::with_capacity(20);
        header_words.extend_from_slice(&[
            magic,
            version,
            0,
            num_data,
            pad_before_cnts,
            num_counters,
            pad_after_cnts,
            0,
            0,
        ]);
        if base_ver >= 11 {
            header_words.extend_from_slice(&[0, 0, 0]);
        }
        header_words.extend_from_slice(&[names_size, counters_delta, 0, names_delta]);
        if base_ver >= 10 {
            header_words.extend_from_slice(&[0, 0]);
        }
        header_words.push(2);

        let mut out = Vec::with_capacity(
            header_words.len() * 8 + data_bytes.len() + cnts_bytes.len() + names_bytes.len() + 32,
        );
        for word in header_words {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(data_bytes);
        out.resize(out.len() + usize::try_from(pad_before_cnts).unwrap_or(0), 0);
        out.extend_from_slice(cnts_bytes);
        out.resize(out.len() + usize::try_from(pad_after_cnts).unwrap_or(0), 0);
        out.extend_from_slice(names_bytes);
        out.resize(out.len() + names_pad, 0);
        out
    }

    /// Reads the configured `.profraw` format version from `COBLANG_PROFRAW_VERSION` (default `11`).
    fn configured_profraw_version() -> u64 {
        rt_pal::rt_env_var("COBLANG_PROFRAW_VERSION")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(11)
    }

    /// Writes serialized `.profraw` bytes to `COBLANG_PROFRAW_OUT` (or raw `fd 1` when `"-"`).
    fn flush_guest_profraw() {
        let raw = serialize_profraw(configured_profraw_version());
        let dest = rt_pal::rt_env_var("COBLANG_PROFRAW_OUT")
            .unwrap_or_else(|| String::from("guest.profraw"));
        if dest == "-" {
            #[cfg(target_os = "unknown")]
            {
                let _ignored = coblang_rt::wasi_pal::wasi_fd_write_all(1, &raw);
            }
            #[cfg(not(target_os = "unknown"))]
            {
                let _ignored = std::io::stdout().write_all(&raw);
                let _ignored = std::io::stdout().flush();
            }
        } else {
            #[cfg(target_os = "unknown")]
            {
                let _ignored = coblang_rt::wasi_pal::fs_write(Path::new(&dest), &raw);
            }
            #[cfg(not(target_os = "unknown"))]
            {
                let _ignored = std::fs::write(&dest, &raw);
            }
        }
    }

    /// Dummy static COBOL entrypoint registered during `coblang_dynload` tests.
    const extern "C" fn dummy_static_cobol_prog() -> i32 {
        7
    }

    /// Dummy pre-exit flush callback verifying hook registration and clear.
    const fn dummy_pre_exit_hook() {}

    /// Dummy ISO 2023 async callback returning `0`.
    const extern "C" fn dummy_async_task() -> i32 {
        0
    }

    /// Dummy cooperative `pthread_create` start routine echoing its argument pointer.
    ///
    /// # Arguments
    ///
    /// * `arg` - Caller-supplied opaque pointer.
    ///
    /// # Safety
    ///
    /// Safe for any `arg` value (returned verbatim without dereferencing).
    unsafe extern "C" fn dummy_pthread_start(arg: *mut c_void) -> *mut c_void {
        let _self_tid = wasi_c_compat::pthread_self();
        arg
    }

    /// Dummy userspace WASI signal handler recording signal delivery.
    ///
    /// # Arguments
    ///
    /// * `_sig` - Delivered signal number.
    const extern "C" fn dummy_user_sig_handler(_sig: c_int) {}

    /// Exercises `coblang_common`, `coblang_sort`, `coblang_fileio::storage`, and `coblang_dynload`.
    fn test_common_sort_storage_dynload() {
        for profile in [
            WasmFeatureProfile::Mvp,
            WasmFeatureProfile::ModernBaseline,
            WasmFeatureProfile::HighPerfSimdTailCall,
            WasmFeatureProfile::ThreadsSharedMem,
            WasmFeatureProfile::Memory64Simd,
        ] {
            let _fs = WasmFeatureSet::from_profile(profile);
        }

        let _pid = coblang_common::current_process_id_or_sandbox();
        set_guest_env("TMPDIR", "/tmp");
        check(
            coblang_common::temp_dir_or_wasi_fallback() == Path::new("/tmp"),
            "tmpdir_override",
        );
        unset_guest_env("TMPDIR");
        let _fallback_tmp = coblang_common::temp_dir_or_wasi_fallback();

        let _ts1 = coblang_common::current_unix_timestamp_utc();
        #[cfg(target_os = "unknown")]
        {
            coblang_common::register_host_unix_clock(None);
            let (sec_fb, _) = coblang_common::current_unix_timestamp_utc();
            check(sec_fb >= 0, "freestanding_fallback_clock");
            coblang_common::register_host_unix_clock(Some(
                coblang_rt::wasi_pal::clock_realtime_unix_timestamp,
            ));
        }

        if let Ok(bounds) = RecordLengthBounds::try_new(16, 16) {
            let sort_cfg = SortSessionConfig::new(bounds);
            check(sort_cfg.max_merge_fan_in() == 64, "sort_cfg");
        }

        test_wasip2_file_seek();
        test_dynload_wasm_paths();
    }

    /// Exercises `std::fs::File::seek_pos` on `wasm32-wasip2` (including `Start`, `End`, `Current`, and error paths).
    #[cfg_attr(
        target_os = "unknown",
        expect(
            clippy::missing_const_for_fn,
            reason = "Performs `std::fs::File` I/O on WASI targets."
        )
    )]
    fn test_wasip2_file_seek() {
        #[cfg(target_os = "wasi")]
        {
            use coblang_fileio::RandomAccessStream as _;
            let p = Path::new("storage_seek_test.bin");
            if let Ok(mut stream) = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(p)
            {
                let _ignored = stream.write_bytes(b"0123456789");
                let _ignored = stream.flush_bytes();
                check(
                    stream.seek_pos(SeekFrom::Start(3)).ok() == Some(3),
                    "seek_start",
                );
                check(
                    stream.seek_pos(SeekFrom::Current(2)).ok() == Some(5),
                    "seek_cur",
                );
                check(
                    stream.seek_pos(SeekFrom::End(-2)).ok() == Some(8),
                    "seek_end",
                );
            }
            let _ignored = rt_pal::rt_fs_remove_file(p);
        }

        #[cfg(all(target_os = "wasi", target_env = "p2"))]
        {
            use coblang_fileio::RandomAccessStream as _;
            use std::mem::ManuallyDrop;
            use std::os::fd::FromRawFd as _;

            // SAFETY: Wrapped in `ManuallyDrop` so `fd_close(9999)` is never invoked on drop.
            let mut bad_file = ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(9999) });
            check(
                bad_file.seek_pos(SeekFrom::Start(0)).is_err(),
                "p2_bad_seek_start",
            );
            check(
                bad_file.seek_pos(SeekFrom::End(0)).is_err(),
                "p2_bad_seek_end",
            );
            check(
                bad_file.seek_pos(SeekFrom::Current(0)).is_err(),
                "p2_bad_seek_cur",
            );
        }
    }

    /// Exercises `coblang_dynload` WebAssembly static TU resolution, `open_shared_object`, and `process_sandbox`.
    fn test_dynload_wasm_paths() {
        let mut cmd = Command::new("echo");
        process_sandbox::configure_isolated_command(&mut cmd);
        process_sandbox::send_group_sigkill_for_pid(42);
        process_sandbox::send_group_sigkill_for_pid(0);

        let cands = candidate_library_filenames("MYMOD");
        check(!cands.is_empty(), "candidate_library_filenames");

        register_static_tu_entry(
            "WASM_COV_STATIC_PROG",
            ResolvedEntrySymbol::from_fn(dummy_static_cobol_prog),
        );
        if let Some((handle, entry)) = resolve_in_current_process("WASM_COV_STATIC_PROG") {
            check(entry.call() == 7, "static_tu_call");
            check(
                handle.lookup_entry("WASM_COV_STATIC_PROG").is_none(),
                "lookup_entry_none",
            );
            check(
                handle.lookup_entry("BAD NAME!").is_none(),
                "lookup_entry_bad",
            );
            check(
                handle.lookup_cobol_entry("WASM_COV_STATIC_PROG").is_none(),
                "lookup_cobol_none",
            );
            check(
                handle.lookup_raw_c_symbol(c"cob_init").is_err(),
                "lookup_raw_c_symbol_err",
            );
            drop(handle);
        } else {
            check(false, "resolve_in_current_process_static");
        }

        let existing_so = Path::new("existing_dummy_mod.wasm");
        let _ignored = rt_pal::rt_fs_write(existing_so, b"\0asm\x01\x00\x00\x00");
        check(
            open_shared_object_global(existing_so).is_err(),
            "open_shared_existing_err",
        );
        check(
            open_shared_object_global(Path::new("missing_dummy_mod.wasm")).is_err(),
            "open_shared_missing_err",
        );
        check(
            preload_module_with_scope(
                "$PWD/existing_dummy_mod.$COB_MODULE_EXT",
                &[PathBuf::from(".")],
                SymbolVisibilityScope::Local,
            )
            .is_err(),
            "preload_placeholders",
        );
        let _ignored = rt_pal::rt_fs_remove_file(existing_so);
    }

    /// Exercises `coblang-rt-abi::lib` and `rt_pal` in preopened-directory mode.
    fn test_lib_and_rt_pal_preopen() {
        register_wasm_pre_exit_flush_hook(None);
        coblang_rt::run_wasm_pre_exit_flush_hook();
        register_wasm_pre_exit_flush_hook(Some(dummy_pre_exit_hook));

        // SAFETY: Valid single-element `argv` array and null `argv` call.
        unsafe {
            cob_init(0, core::ptr::null());
            let arg0 = c"wasm_cov_prog";
            let ptrs = [arg0.as_ptr()];
            cob_init(0, ptrs.as_ptr());
            cob_init(1, ptrs.as_ptr());
            cob_init(1, core::ptr::null());
        }
        set_wasm_guest_pid_override(TEST_RPC_PID);
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
        });

        check(rt_pal::has_host_filesystem(), "has_host_fs_preopen");
        let probe = rt_pal::rt_pal_dynload_fs_probe();
        let p_short = Path::new("rt_pal_short.bin");
        let p_long = Path::new("rt_pal_long.bin");
        let p_bad_utf8 = Path::new("rt_pal_bad_utf8.bin");
        let _ignored = rt_pal::rt_fs_write(p_short, b"ab");
        let _ignored = rt_pal::rt_fs_write(p_long, b"abcd1234");
        let _ignored = rt_pal::rt_fs_write(p_bad_utf8, &[0xFF, 0xFE]);
        let _ignored = rt_pal::rt_fs_append(p_short, b"c");
        check(rt_pal::rt_fs_exists(p_short), "rt_fs_exists");
        check((probe.is_file)(p_short), "probe_is_file");
        check((probe.is_dir)(Path::new(".")), "probe_is_dir");
        check((probe.read_dir)(Path::new(".")).is_some(), "probe_read_dir");
        check((probe.read_prefix4)(p_short).is_none(), "prefix4_short");
        check(
            (probe.read_prefix4)(p_long) == Some(*b"abcd"),
            "prefix4_long",
        );
        check(
            (probe.read_prefix4)(Path::new("no_such_prefix4.bin")).is_none(),
            "prefix4_missing",
        );
        let _cwd = (probe.current_dir)();
        check(rt_pal::rt_fs_file_len(p_long) == Some(8), "rt_fs_file_len");
        check(
            rt_pal::rt_fs_read_to_string(p_long).is_ok(),
            "read_to_str_ok",
        );
        check(
            rt_pal::rt_fs_read_to_string(p_bad_utf8).is_err(),
            "read_to_str_bad",
        );
        let _ignored = rt_pal::rt_fs_set_len(p_long, 4);
        let p_ren = Path::new("rt_pal_renamed.bin");
        let p_cp = Path::new("rt_pal_copied.bin");
        let _ignored = rt_pal::rt_fs_rename(p_long, p_ren);
        let _ignored = rt_pal::rt_fs_copy(p_ren, p_cp);
        let _ignored = rt_pal::rt_fs_create_dir(Path::new("rt_pal_d1"));
        let _ignored = rt_pal::rt_fs_create_dir_all(Path::new("rt_pal_d1/sub"));
        let _ignored = rt_pal::rt_fs_remove_dir(Path::new("rt_pal_d1/sub"));
        let _ignored = rt_pal::rt_fs_remove_dir(Path::new("rt_pal_d1"));
        let _ignored = rt_pal::rt_fs_canonicalize_or_normalize(Path::new("rel_norm.txt"));
        let _ignored = rt_pal::rt_fs_canonicalize_or_normalize(Path::new("/abs_norm.txt"));
        let orig_cwd = rt_pal::rt_current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let _ignored = rt_pal::rt_set_current_dir(&orig_cwd);
        let _ms = rt_pal::rt_monotonic_ms();
        rt_pal::rt_sleep_ms(0);
        set_guest_env("COBLANG_RT_PAL_TMP_KEY", "1");
        check(
            rt_pal::rt_env_is_set("COBLANG_RT_PAL_TMP_KEY"),
            "rt_env_is_set_t",
        );
        unset_guest_env("COBLANG_RT_PAL_TMP_KEY");
        check(
            !rt_pal::rt_env_is_set("COBLANG_RT_PAL_TMP_KEY"),
            "rt_env_is_set_f",
        );
        let _args = rt_pal::rt_args();
        let _ignored = rt_pal::rt_fs_remove_file(p_short);
        let _ignored = rt_pal::rt_fs_remove_file(p_bad_utf8);
        let _ignored = rt_pal::rt_fs_remove_file(p_ren);
        let _ignored = rt_pal::rt_fs_remove_file(p_cp);
        test_rt_pal_stdio_streams();
    }

    /// Exercises `RtStdout`, `RtStderr`, `RtStdin`, and `RtLineStdinBufReader` across virtual and WASI stdio.
    fn test_rt_pal_stdio_streams() {
        set_virtual_stdio_enabled(true);
        feed_virtual_stdin_bytes(b"line1\nline2\n");
        let _ignored = rt_pal::rt_stdout().write(b"v_out");
        let _ignored = rt_pal::rt_stdout().flush();
        let _ignored = rt_pal::rt_stderr().write(b"v_err");
        let _ignored = rt_pal::rt_stderr().flush();
        check(
            rt_pal::rt_stdin().read(&mut []).ok() == Some(0),
            "stdin_empty",
        );
        let mut line_rdr = rt_pal::RtLineStdinBufReader::default();
        check(line_rdr.read(&mut []).ok() == Some(0), "line_rdr_empty");
        let mut two = [0_u8; 2];
        check(line_rdr.read(&mut two).ok() == Some(2), "line_rdr_partial");
        let rest_len = line_rdr.fill_buf().map_or(0, <[u8]>::len);
        line_rdr.consume(rest_len);
        let mut next_buf = [0_u8; 8];
        check(
            line_rdr.read(&mut next_buf).ok() == Some(6),
            "line_rdr_next",
        );

        set_virtual_stdio_enabled(false);
        let _ignored = rt_pal::rt_stdout().write(b"");
        let _ignored = rt_pal::rt_stdout().flush();
        let _ignored = rt_pal::rt_stderr().write(b"");
        let _ignored = rt_pal::rt_stderr().flush();
        let mut host_in_byte = [0_u8; 1];
        let _ignored = rt_pal::rt_stdin().read(&mut host_in_byte);
    }

    /// Exercises `m10_abi::coblang_rt_accept`, `cob_io_string_abi::cob_accept`, and `field_abi::flush_printer_payload`.
    fn test_accept_and_display_printer() {
        set_virtual_stdio_enabled(false);
        let redir_in = Path::new("accept_redir_in.txt");
        let _ignored = rt_pal::rt_fs_write(redir_in, b"HELLO\nWORLD\n");
        set_guest_env("COB_STDIN_FILE", "accept_redir_in.txt");
        // SAFETY: Valid local stack buffers for `CobField` and destination bytes.
        unsafe {
            cob_set_runtime_option(COB_SET_RUNTIME_RESCAN_ENV, core::ptr::null_mut());
            let rc1 = coblang_rt_accept(0, 1, core::ptr::null_mut(), 0, core::ptr::null(), 0);
            check(rc1 == 0, "m10_accept_redir");

            let attr = CobFieldAttr {
                field_type: COB_TYPE_ALPHANUMERIC,
                digits: 0,
                scale: 0,
                flags: 0,
                pic_ptr: core::ptr::null(),
            };
            let mut f_buf = [b' '; 8];
            let mut fld = CobField {
                size: f_buf.len(),
                data: f_buf.as_mut_ptr(),
                attr: &raw const attr,
            };
            cob_accept(&raw mut fld);
            with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
            unset_guest_env("COB_STDIN_FILE");

            let rc_date = coblang_rt_accept(1, 1, core::ptr::null_mut(), 0, core::ptr::null(), 0);
            check(rc_date == 0, "m10_accept_date");
            let rc_stdin = coblang_rt_accept(0, 1, core::ptr::null_mut(), 0, core::ptr::null(), 0);
            check(rc_stdin == 0, "m10_accept_host_stdin");
            cob_accept(&raw mut fld);
        }
        let _ignored = rt_pal::rt_fs_remove_file(redir_in);

        set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
        set_guest_env("COB_DISPLAY_PRINT_PIPE", "lpr");
        // SAFETY: `b"PRN"` is a valid 3-byte slice.
        unsafe {
            stage_next_rpc_done(0, b"", b"");
            coblang_rt_disp_begin();
            coblang_rt_disp_push_raw(b"PRN".as_ptr(), 3);
            check(coblang_rt_disp_flush(2, 1) == 0, "printer_pipe_ok");

            stage_next_rpc_done(1, b"", b"");
            coblang_rt_disp_begin();
            coblang_rt_disp_push_raw(b"PRN".as_ptr(), 3);
            check(coblang_rt_disp_flush(2, 1) != 0, "printer_pipe_fail");

            advance_rpc_seq_for_timeout();
            coblang_rt_disp_begin();
            coblang_rt_disp_push_raw(b"PRN".as_ptr(), 3);
            let _ignored = coblang_rt_disp_flush(2, 1);
        }
        unset_guest_env("COB_DISPLAY_PRINT_PIPE");
        // SAFETY: `b"P"` is a valid 1-byte slice.
        unsafe {
            coblang_rt_disp_begin();
            coblang_rt_disp_push_raw(b"P".as_ptr(), 1);
            let _ignored = coblang_rt_disp_flush(2, 1);
        }
    }

    /// Exercises `m11_abi`, `m13_abi`, `cobol2023_abi`, and `screen_abi` WASM-specific paths.
    fn test_m11_m13_cobol2023_screen() {
        let local_byte = 42_u8;
        let valid_ptr = &raw const local_byte;
        let oob_ptr = core::ptr::with_exposed_provenance::<u8>(usize::MAX - 16);
        check(
            is_readable_memory_range(valid_ptr.addr(), 1),
            "m13_readable_valid",
        );
        check(
            !is_readable_memory_range(usize::MAX - 8, 4),
            "m13_readable_oob",
        );

        // SAFETY: Metadata slices are valid static literals; fatal signal exit is intercepted by `cob_enter_exception_check`.
        unsafe {
            let rc_ok = coblang_rt_check_based(
                valid_ptr,
                b"t.cob:1".as_ptr(),
                7,
                b"R".as_ptr(),
                1,
                b"I".as_ptr(),
                1,
            );
            check(rc_ok == 0, "check_based_ok");

            cob_enter_exception_check(core::ptr::null_mut(), None);
            let rc_oob = coblang_rt_check_based(
                oob_ptr,
                b"t.cob:2".as_ptr(),
                7,
                b"R".as_ptr(),
                1,
                b"I".as_ptr(),
                1,
            );
            check(rc_oob == 1, "check_based_oob");

            set_guest_env("COB_SIGNAL_REGIME", "0");
            let _prev = wasi_c_compat::signal(11, (cob_sig_handler as *const ()).cast_mut());
            cob_enter_exception_check(core::ptr::null_mut(), None);
            let rc_null_sig = coblang_rt_check_based(
                core::ptr::null(),
                b"t.cob:3".as_ptr(),
                7,
                b"R".as_ptr(),
                1,
                b"I".as_ptr(),
                1,
            );
            check(rc_null_sig == 1, "check_based_null_sig");

            let _prev2 =
                wasi_c_compat::signal(11, (wasi_c_compat::__SIG_IGN as *const ()).cast_mut());
            with_c_abi_state(|st| st.stop_run_exit_enabled = false);
            let rc_null_ign = coblang_rt_check_based(
                core::ptr::null(),
                b"t.cob:4".as_ptr(),
                7,
                b"R".as_ptr(),
                1,
                b"I".as_ptr(),
                1,
            );
            check(rc_null_ign == 1, "check_based_null_ign");
            unset_guest_env("COB_SIGNAL_REGIME");
        }

        // SAFETY: `dummy_async_task` is a valid zero-arg C-ABI function, and `h_join`/`done_cnt` are valid stack slots.
        unsafe {
            let h_det = coblang_rt_async_spawn_fn(Some(dummy_async_task), 1);
            check(h_det == 0, "async_detached");
            let h_join = coblang_rt_async_spawn_fn(Some(dummy_async_task), 0);
            let mut done_cnt = 0_i64;
            check(
                coblang_rt_async_wait(&raw const h_join, 1, 0, &raw mut done_cnt) == 0,
                "async_wait",
            );
            let _h_pending = coblang_rt_async_spawn_fn(Some(dummy_async_task), 0);
        }
        reset_cobol2023_runtime_state();
        test_screen_tty_and_poll();
    }

    /// Exercises `screen_abi::should_write_live_tty` and `screen_abi::poll_stdin_byte`.
    fn test_screen_tty_and_poll() {
        unset_guest_env("COBLANG_HEADLESS_PTY");
        unset_guest_env("TERM");
        let _t0 = should_write_live_tty(1, 0);
        set_guest_env("TERM", "   ");
        let _t1 = should_write_live_tty(1, 0);
        set_guest_env("TERM", "dumb");
        let _t2 = should_write_live_tty(1, 0);
        set_guest_env("TERM", "xterm-256color");
        check(should_write_live_tty(1, 0), "tty_xterm");
        unset_guest_env("TERM");

        set_virtual_stdio_enabled(false);
        let mut la = VecDeque::new();
        let _r_ok = poll_stdin_byte(0, &mut la, 0);
        while la.pop_front().is_some() {}
        let mut drain = [0_u8; 256];
        let _ignored = rt_pal::rt_stdin().read(&mut drain);
        let r_eof = poll_stdin_byte(0, &mut la, -1);
        check(matches!(r_eof, Some(Err(_))), "poll_stdin_eof");
        let r_err = poll_stdin_byte(9999, &mut la, -1);
        check(matches!(r_err, Some(Err(_))), "poll_stdin_bad_fd");

        #[cfg(target_os = "wasi")]
        {
            use std::os::fd::AsRawFd as _;
            let p_in = Path::new("wasi_poll_fd.txt");
            let _ignored = rt_pal::rt_fs_write(p_in, b"XY\n");
            if let Ok(f) = std::fs::File::open(p_in) {
                let mut f_la = VecDeque::new();
                let r_fd = poll_stdin_byte(f.as_raw_fd(), &mut f_la, -1);
                check(matches!(r_fd, Some(Ok(b'X'))), "poll_stdin_wasi_file_fd");
            }
            let _ignored = rt_pal::rt_fs_remove_file(p_in);
        }

        #[cfg(target_os = "unknown")]
        {
            let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
            vt.poll_oneoff = mock_poll_timeout;
            coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
                let mut empty_la = VecDeque::new();
                check(
                    poll_stdin_byte(0, &mut empty_la, 1).is_none(),
                    "poll_stdin_timeout",
                );
            });
        }
    }

    /// Exercises `cob_builtins_abi` (`SYSTEM`, `CBL_CHECK_FILE_EXIST`, `C_FILEINFO`, `sleep_duration_portable`, and `X"91"`).
    fn test_builtins_and_x91() {
        set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
        // SAFETY: All pointer arguments reference valid NUL-terminated or fixed-size stack buffers.
        unsafe {
            stage_next_rpc_done(0, b"ok\n", b"err\n");
            check(SYSTEM(c"echo hi".as_ptr().cast()) == 0, "system_rpc_ok");
            advance_rpc_seq_for_timeout();
            check(
                SYSTEM(c"echo fail".as_ptr().cast()) == -1,
                "system_rpc_timeout",
            );

            let f_exist = Path::new("cbl_exist_test.dat");
            let _ignored = rt_pal::rt_fs_write(f_exist, b"12345");
            let mut details = [0_u8; 24];
            let mut info16 = [0_u8; 16];
            check(
                CBL_CHECK_FILE_EXIST(c"cbl_exist_test.dat".as_ptr().cast(), details.as_mut_ptr())
                    == 0,
                "cbl_exist_ok",
            );
            check(
                CBL_CHECK_FILE_EXIST(c"cbl_missing_999.dat".as_ptr().cast(), details.as_mut_ptr())
                    == 35,
                "cbl_exist_missing",
            );
            check(
                C_FILEINFO(c"cbl_exist_test.dat".as_ptr().cast(), info16.as_mut_ptr()) == 0,
                "c_fileinfo_ok",
            );
            check(
                C_FILEINFO(c"cbl_missing_999.dat".as_ptr().cast(), info16.as_mut_ptr()) == 1,
                "c_fileinfo_missing",
            );
            let _ignored = rt_pal::rt_fs_remove_file(f_exist);

            unset_guest_env("COBLANG_SLEEP_SCALE_MS");
            set_guest_env("COB_SIGNAL_REGIME", "2");
            let _ignored = rt_pal::rt_fs_write(Path::new("_coblang_sigterm.req"), b"1");
            let zero_ns = 0_i64.to_be_bytes();
            let _ignored =
                coblang_rt::cob_builtins_abi::nanosleep_with_meta(zero_ns.as_ptr(), 8, true);
            let sub_ns = 500_i64.to_be_bytes();
            let _ignored =
                coblang_rt::cob_builtins_abi::nanosleep_with_meta(sub_ns.as_ptr(), 8, true);
            let two_ms_ns = 2_000_000_i64.to_be_bytes();
            let _ignored =
                coblang_rt::cob_builtins_abi::nanosleep_with_meta(two_ms_ns.as_ptr(), 8, true);
            let _ignored = C_SLEEP(b"0000".as_ptr());
            let _ignored = CBL_OC_NANOSLEEP(zero_ns.as_ptr());

            #[cfg(target_os = "unknown")]
            {
                SIGTERM_UNLINK_CALLS.store(0, Ordering::SeqCst);
                let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
                vt.path_unlink_file = mock_unlink_second;
                coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
                    let _ignored = coblang_rt::cob_builtins_abi::nanosleep_with_meta(
                        zero_ns.as_ptr(),
                        8,
                        true,
                    );
                });
            }
            unset_guest_env("COB_SIGNAL_REGIME");
        }
        test_x91_output_refresh();
        test_x91_input_armed_fstat();
    }

    /// Builds a minimal [`FileConnectorWireSpec`] for `fileio_abi` and `X"91"` tests.
    ///
    /// # Arguments
    ///
    /// * `fc_id` - Unique unit connector index.
    /// * `org` - File organization.
    /// * `assign` - Static/dynamic `ASSIGN TO` kind.
    /// * `lock_mode` - Connector `LOCK MODE`.
    /// * `sharing` - Optional connector `SHARING WITH` mode.
    fn make_wire_spec(
        fc_id: u32,
        org: HirFileOrganization,
        assign: WireAssignKind,
        lock_mode: HirFileLockMode,
        sharing: Option<HirFileSharingMode>,
    ) -> FileConnectorWireSpec {
        let pk = if org == HirFileOrganization::Indexed {
            vec![HirKeySegment {
                offset: 0,
                length: 4,
            }]
        } else {
            Vec::new()
        };
        FileConnectorWireSpec {
            identity: WireConnectorIdentity::UnitOwned {
                owner_unit: 99,
                owner_fc: fc_id,
            },
            file_name: format!("WF{fc_id}"),
            organization: org,
            access_mode: HirFileAccessMode::Sequential,
            optionality: HirFileOptionality::Optional,
            assign,
            record_format: HirRecordFormat::Fixed,
            min_record_bytes: 8,
            max_record_bytes: 8,
            relative_key_digits: 0,
            lock_mode,
            sharing_mode: sharing,
            padding_byte: b' ',
            print_mode: HirPrintAdvancingMode::RawBinary,
            collating_ranks: None,
            primary_key_segments: pk,
            alternate_keys: Vec::new(),
        }
    }

    /// Invokes `dispatch_x91_builtin` with `fun_code` against a `LINE SEQUENTIAL` `spec`.
    ///
    /// # Arguments
    ///
    /// * `fun_code` - `X"91"` function code (`46` or `47`).
    /// * `spec` - Encoded connector wire spec.
    /// * `fstat` - 2-byte `FILE STATUS` buffer.
    fn invoke_x91_ls_bridge(fun_code: u8, spec: &[u8], fstat: &mut [u8; 2]) {
        // SAFETY: `spec`, `fstat`, and `br` are valid stack allocations.
        unsafe {
            let mut res_b = 0_u8;
            let br = coblang_rt::cob_builtins_abi::CobX91FileBridge {
                magic: coblang_rt::cob_builtins_abi::COB_X91_FILE_BRIDGE_MAGIC,
                spec_ptr: spec.as_ptr(),
                spec_len: spec.len(),
                dyn_ptr: core::ptr::null(),
                dyn_len: 0,
                status_ptr: fstat.as_mut_ptr(),
                is_line_sequential: 1,
            };
            let args = [
                (&raw mut res_b).addr(),
                (&raw const fun_code).addr(),
                (&raw const br).addr(),
            ];
            let _ignored = dispatch_x91_builtin(&args, &[1, 1, size_of_val(&br)], &[1, 1, 0]);
        }
    }

    /// Exercises `inspect_open_x91_connector` across non-LS, closed-LS, `OUTPUT` offset 0, and `OUTPUT` offset > 0 connectors.
    fn test_x91_output_refresh() {
        let seq_spec = encode_file_connector_spec(&make_wire_spec(
            1,
            HirFileOrganization::Sequential,
            WireAssignKind::Literal(String::from("x91_seq_other.dat")),
            HirFileLockMode::Default,
            None,
        ));
        let ls_other_spec = encode_file_connector_spec(&make_wire_spec(
            2,
            HirFileOrganization::LineSequential,
            WireAssignKind::Literal(String::from("x91_ls_other.txt")),
            HirFileLockMode::Default,
            None,
        ));
        let ls_out0 = encode_file_connector_spec(&make_wire_spec(
            3,
            HirFileOrganization::LineSequential,
            WireAssignKind::Literal(String::from("x91_ls_out0.txt")),
            HirFileLockMode::Default,
            None,
        ));
        let ls_out1 = encode_file_connector_spec(&make_wire_spec(
            4,
            HirFileOrganization::LineSequential,
            WireAssignKind::Literal(String::from("x91_ls_out1.txt")),
            HirFileLockMode::Default,
            None,
        ));
        let mut fstat = *b"00";
        for sp in [&seq_spec, &ls_other_spec, &ls_out0] {
            open_wire(sp, 1, 0, &mut fstat);
        }
        close_wire(&ls_other_spec, &mut fstat);
        // SAFETY: `fstat` and literal metadata slices are valid stack/static buffers.
        unsafe {
            arm_x91_bad_char_fstat(fstat.as_mut_ptr().addr(), -9999, 0);
            let _ignored = coblang_rt_check_based(
                fstat.as_ptr(),
                b"x:a".as_ptr(),
                3,
                b"S".as_ptr(),
                1,
                b"S".as_ptr(),
                1,
            );
        }
        fstat = *b"00";
        invoke_x91_ls_bridge(47, &ls_other_spec, &mut fstat);
        invoke_x91_ls_bridge(47, &ls_out0, &mut fstat);
        close_wire(&ls_out0, &mut fstat);

        open_wire(&ls_out1, 1, 0, &mut fstat);
        write_wire(&ls_out1, b"ABCDEFGH", &mut fstat);
        invoke_x91_ls_bridge(47, &ls_out1, &mut fstat);
        for sp in [&seq_spec, &ls_out1] {
            close_wire(sp, &mut fstat);
        }
        for p in [
            "x91_seq_other.dat",
            "x91_ls_other.txt",
            "x91_ls_out0.txt",
            "x91_ls_out1.txt",
        ] {
            let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
        }
    }

    /// Opens `spec` with `(mode, opt)` and zero `LINAGE` / `DECLARATIVES`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Encoded connector wire spec.
    /// * `mode` - Open mode (`0=Input`, `1=Output`, `2=Io`, `3=Extend`).
    /// * `opt` - Open option code.
    /// * `fstat` - 2-byte `FILE STATUS` buffer.
    fn open_wire(spec: &[u8], mode: i32, opt: i32, fstat: &mut [u8; 2]) {
        // SAFETY: `spec` and `fstat` are valid slices.
        unsafe {
            let _ignored = coblang_rt_file_open(
                spec.as_ptr(),
                spec.len(),
                core::ptr::null(),
                0,
                mode,
                opt,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
        }
    }

    /// Closes `spec` with standard disposition `0`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Encoded connector wire spec.
    /// * `fstat` - 2-byte `FILE STATUS` buffer.
    fn close_wire(spec: &[u8], fstat: &mut [u8; 2]) {
        // SAFETY: `spec` and `fstat` are valid slices.
        unsafe {
            let _ignored =
                coblang_rt_file_close(spec.as_ptr(), spec.len(), 0, fstat.as_mut_ptr(), 0);
        }
    }

    /// Writes `rec` to open `spec` (`rel_key = 1`).
    ///
    /// # Arguments
    ///
    /// * `spec` - Encoded connector wire spec.
    /// * `rec` - Record payload bytes.
    /// * `fstat` - 2-byte `FILE STATUS` buffer.
    fn write_wire(spec: &[u8], rec: &[u8], fstat: &mut [u8; 2]) {
        // SAFETY: `spec`, `rec`, and `fstat` are valid slices.
        unsafe {
            let _ignored = coblang_rt_file_write(
                spec.as_ptr(),
                spec.len(),
                rec.as_ptr(),
                rec.len(),
                0,
                0,
                1,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
        }
    }

    /// Reads next sequential record from open `spec` into `rec` with `lock_code`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Encoded connector wire spec.
    /// * `rec` - Mutable destination record slice.
    /// * `lock_code` - Read lock policy (`0=Default`, `1=WithLock`).
    /// * `fstat` - Optional 2-byte `FILE STATUS` buffer.
    fn read_wire(spec: &[u8], rec: &mut [u8], lock_code: i32, fstat: Option<&mut [u8; 2]>) {
        let st_ptr = fstat.map_or(core::ptr::null_mut(), |s| s.as_mut_ptr());
        // SAFETY: `spec`, `rec`, and `st_ptr` are valid slices/null.
        unsafe {
            let _ignored = coblang_rt_file_read(
                spec.as_ptr(),
                spec.len(),
                rec.as_mut_ptr(),
                rec.len(),
                0,
                0,
                core::ptr::null(),
                0,
                0,
                lock_code,
                0,
                st_ptr,
                0,
            );
        }
    }

    /// Exercises `X"91"` function 46 `INPUT` seek reopen (`cur_off > 0`) and `poll_armed_x91_bad_char_fstat`.
    fn test_x91_input_armed_fstat() {
        let ls_path = "x91_ls_test.txt";
        let _ignored = rt_pal::rt_fs_write(Path::new(ls_path), b"\x01BADLINE\n");
        let ls_spec = encode_file_connector_spec(&make_wire_spec(
            5,
            HirFileOrganization::LineSequential,
            WireAssignKind::Literal(String::from(ls_path)),
            HirFileLockMode::Default,
            None,
        ));
        let mut fstat = *b"00";
        let mut rec = [b' '; 8];
        open_wire(&ls_spec, 0, 0, &mut fstat);
        // SAFETY: All wire specs, record buffers, and `CobX91FileBridge` pointers are valid stack allocations.
        unsafe {
            let bridge = coblang_rt::cob_builtins_abi::CobX91FileBridge {
                magic: coblang_rt::cob_builtins_abi::COB_X91_FILE_BRIDGE_MAGIC,
                spec_ptr: ls_spec.as_ptr(),
                spec_len: ls_spec.len(),
                dyn_ptr: core::ptr::null(),
                dyn_len: 0,
                status_ptr: fstat.as_mut_ptr(),
                is_line_sequential: 1,
            };
            let mut res_code = 0_u8;
            let fun_46 = 46_u8;
            let x91_args = [
                (&raw mut res_code).addr(),
                (&raw const fun_46).addr(),
                (&raw const bridge).addr(),
            ];
            fstat = *b"00";
            let _ignored =
                dispatch_x91_builtin(&x91_args, &[1, 1, size_of_val(&bridge)], &[1, 1, 0]);
            let _ignored = coblang_rt_check_based(
                fstat.as_ptr(),
                b"x:0".as_ptr(),
                3,
                b"S".as_ptr(),
                1,
                b"S".as_ptr(),
                1,
            );
            check(&fstat == b"00", "x91_armed_not_yet");

            let _ignored = rt_pal::rt_fs_write(Path::new(ls_path), b"GOODLINE\nSECOND\n");
            read_wire(&ls_spec, &mut rec, 0, None);
            let _ignored = coblang_rt_check_based(
                fstat.as_ptr(),
                b"x:1".as_ptr(),
                3,
                b"S".as_ptr(),
                1,
                b"S".as_ptr(),
                1,
            );
            check(&fstat == b"71", "x91_armed_71_advance");

            let _ignored =
                dispatch_x91_builtin(&x91_args, &[1, 1, size_of_val(&bridge)], &[1, 1, 0]);

            fstat = *b"00";
            arm_x91_bad_char_fstat(fstat.as_mut_ptr().addr(), -9999, 0);
            let _ignored = coblang_rt_check_based(
                fstat.as_ptr(),
                b"x:3".as_ptr(),
                3,
                b"S".as_ptr(),
                1,
                b"S".as_ptr(),
                1,
            );
            check(&fstat == b"71", "x91_armed_71_closed");
        }
        close_wire(&ls_spec, &mut fstat);
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(ls_path));
    }

    /// Exercises `cob_gcobol_posix_abi` and `wasi_c_compat` across WASI and freestanding targets.
    fn test_posix_and_wasi_c_compat() {
        let prev_vfs = coblang_rt::wasm_host_abi::is_memory_vfs_mode_active();
        set_force_memory_vfs_mode(true);
        coblang_fileio::global_memory_vfs().mount_file(Path::new("vfs_posix.txt"), b"hello");
        // SAFETY: All C strings and `CobPosixStatBuf` out-pointers are valid stack objects.
        unsafe {
            let mut st_buf = CobPosixStatBuf::default();
            check(
                posix_stat(
                    c"vfs_posix.txt".as_ptr(),
                    &raw mut st_buf,
                    size_of::<CobPosixStatBuf>(),
                ) == 0,
                "posix_stat_vfs",
            );
            check(
                posix_stat(
                    c"vfs_missing_999.txt".as_ptr(),
                    &raw mut st_buf,
                    size_of::<CobPosixStatBuf>(),
                ) == -1,
                "posix_stat_vfs_missing",
            );
            set_force_memory_vfs_mode(prev_vfs);

            #[cfg(not(target_os = "unknown"))]
            {
                let fd = posix_open(
                    c"wasi_posix_io.txt".as_ptr(),
                    COB_POSIX_O_CREAT | COB_POSIX_O_TRUNC | COB_POSIX_O_RDWR,
                    0o644,
                );
                check(fd >= 1000, "posix_open_wasi");
                check(posix_write(fd, b"ABCD".as_ptr(), 4) == 4, "posix_write_vfd");
                check(posix_close(fd) == 0, "posix_close_vfd");
                let rfd = posix_open(c"wasi_posix_io.txt".as_ptr(), COB_POSIX_O_RDONLY, 0);
                let mut rbuf = [0_u8; 4];
                check(posix_read(rfd, rbuf.as_mut_ptr(), 4) == 4, "posix_read_vfd");
                check(posix_close(rfd) == 0, "posix_close_rfd");
                check(
                    posix_stat(
                        c"wasi_posix_io.txt".as_ptr(),
                        &raw mut st_buf,
                        size_of::<CobPosixStatBuf>(),
                    ) == 0,
                    "posix_stat_wasi",
                );
                let _ignored = rt_pal::rt_fs_remove_file(Path::new("wasi_posix_io.txt"));
            }

            set_virtual_stdio_enabled(true);
            feed_virtual_stdin_bytes(b"Z");
            let mut one = [0_u8; 1];
            check(posix_read(0, one.as_mut_ptr(), 1) == 1, "posix_read_stdin");
            check(
                posix_read(9999, one.as_mut_ptr(), 1) == -1,
                "posix_read_bad",
            );
            check(posix_write(1, b"O".as_ptr(), 1) == 1, "posix_write_out");
            check(posix_write(2, b"E".as_ptr(), 1) == 1, "posix_write_err");
            check(posix_write(9999, b"X".as_ptr(), 1) == -1, "posix_write_bad");
            check(posix_close(9999) == -1, "posix_close_bad");
            set_virtual_stdio_enabled(false);

            #[cfg(target_os = "unknown")]
            {
                let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
                vt.fd_read = mock_rw_fail;
                vt.fd_write = mock_rw_fail;
                coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
                    check(posix_read(0, one.as_mut_ptr(), 1) == -1, "posix_read_0_err");
                    check(posix_write(1, b"O".as_ptr(), 1) == -1, "posix_write_1_err");
                    check(posix_write(2, b"E".as_ptr(), 1) == -1, "posix_write_2_err");
                });
            }
        }

        test_hosted_globals_and_fork_rpc();
        test_wasi_c_compat_symbols();
    }

    /// Exercises hosted `errno`, stdio pointers, `TZ` globals, and `fork`/`waitpid` host RPC bridges.
    fn test_hosted_globals_and_fork_rpc() {
        check(!hosted_errno_ptr().is_null(), "hosted_errno_ptr");
        let stdio_fn =
            core::hint::black_box(hosted_stdio_ptr as fn(HostedStdioKind) -> *mut c_void);
        check(!stdio_fn(HostedStdioKind::Stdin).is_null(), "stdio_in");
        check(!stdio_fn(HostedStdioKind::Stdout).is_null(), "stdio_out");
        check(!stdio_fn(HostedStdioKind::Stderr).is_null(), "stdio_err");
        unset_guest_env("TZ");
        let _tz_unset = hosted_tz_globals();
        set_guest_env("TZ", "EST5EDT");
        let (tz_ptr, tz_sec, dst) = hosted_tz_globals();
        check(
            !tz_ptr.is_null() && tz_sec == 18_000 && dst == 1,
            "hosted_tz",
        );
        unset_guest_env("TZ");

        set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
        stage_next_rpc_done(123, b"", b"");
        check(posix_fork_flushed() == 123, "fork_rpc_ok");
        stage_next_rpc_done(7 << 8, b"", b"");
        check(posix_waitpid_status(123) == 7, "waitpid_rpc_ok");
        stage_next_rpc_done(-1, b"", b"");
        check(posix_waitpid_status(123) == -1, "waitpid_rpc_neg");
        unset_guest_env("COBLANG_WASM_HOST_RPC_DIR");
        check(posix_fork_flushed() == -1, "fork_enosys");
        check(posix_waitpid_status(123) == -1, "waitpid_enosys");
        set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
    }

    /// Exercises every function and branch in `cob_gcobol_posix_abi::wasi_c_compat`.
    fn test_wasi_c_compat_symbols() {
        wasi_c_compat::__SIG_IGN(15);
        wasi_c_compat::__SIG_ERR(15);
        let err_p = (wasi_c_compat::__SIG_ERR as *const ()).cast_mut();
        let ign_p = (wasi_c_compat::__SIG_IGN as *const ()).cast_mut();
        let max_p = core::ptr::with_exposed_provenance_mut::<()>(usize::MAX);
        check(
            core::ptr::eq(wasi_c_compat::signal(0, core::ptr::null_mut()), err_p),
            "sig_0",
        );
        check(
            core::ptr::eq(wasi_c_compat::signal(65, core::ptr::null_mut()), err_p),
            "sig_65",
        );
        check(
            core::ptr::eq(wasi_c_compat::signal(15, err_p), err_p),
            "sig_err_in",
        );
        check(
            core::ptr::eq(wasi_c_compat::signal(15, max_p), err_p),
            "sig_max_in",
        );

        let _old1 = wasi_c_compat::signal(15, ign_p);
        check(wasi_c_compat::raise(0) == -1, "raise_0");
        check(wasi_c_compat::raise(65) == -1, "raise_65");
        check(wasi_c_compat::raise(15) == 0, "raise_ign");

        let user_p = (dummy_user_sig_handler as *const ()).cast_mut();
        let _old2 = wasi_c_compat::signal(15, user_p);
        check(wasi_c_compat::raise(15) == 0, "raise_custom");

        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        let _old3 = wasi_c_compat::signal(15, core::ptr::null_mut());
        check(wasi_c_compat::raise(15) == 0, "raise_dfl_nonexit");
        posix_exit(0);

        let open_handle = wasi_c_compat::dlopen(core::ptr::null(), 0);
        let ns_open_handle = wasi_c_compat::dlmopen(0, core::ptr::null(), 0);
        check(
            !open_handle.is_null() && !ns_open_handle.is_null(),
            "dlopen_dlmopen",
        );
        check(wasi_c_compat::dlerror().is_null(), "dlerror");
        // SAFETY: All symbol pointers are NUL-terminated literals; thread pointers are valid stack slots.
        unsafe {
            check(
                wasi_c_compat::dlsym(open_handle, core::ptr::null()).is_null(),
                "dlsym_null",
            );
            for sym in [
                c"cob_init",
                c"cob_init_nomain",
                c"cob_resolve",
                c"cob_tidy",
                c"cob_stop_run",
                c"cob_call",
                c"SYSTEM",
                c"NO_SUCH_SYM_999",
            ] {
                let _p = wasi_c_compat::dlsym(open_handle, sym.as_ptr());
            }
            check(wasi_c_compat::dlclose(open_handle) == 0, "dlclose");

            let mut tid = 0_usize;
            let token = 0x1234_usize as *mut c_void;
            check(
                wasi_c_compat::pthread_create(
                    core::ptr::null_mut(),
                    core::ptr::null(),
                    Some(dummy_pthread_start),
                    token,
                ) == 22,
                "pthread_null_out",
            );
            check(
                wasi_c_compat::pthread_create(&raw mut tid, core::ptr::null(), None, token) == 22,
                "pthread_none_fn",
            );
            check(
                wasi_c_compat::pthread_create(
                    &raw mut tid,
                    core::ptr::null(),
                    Some(dummy_pthread_start),
                    token,
                ) == 0,
                "pthread_ok",
            );
            let mut joined: *mut c_void = core::ptr::null_mut();
            check(
                wasi_c_compat::pthread_join(tid, &raw mut joined) == 0,
                "pthread_join_out",
            );
            check(joined == token, "pthread_retval");
            check(
                wasi_c_compat::pthread_join(99999, core::ptr::null_mut()) == 0,
                "pthread_join_null",
            );

            #[cfg(target_os = "wasi")]
            test_wasi_wrap_fopen();
        }
    }

    /// Exercises `wasi_c_compat::__wrap_fopen` across read/write/append and error mappings on `target_os = "wasi"`.
    ///
    /// # Safety
    ///
    /// Invokes `wasi-libc` `fclose` only on non-null streams opened by `__wrap_fopen`.
    #[cfg(target_os = "wasi")]
    unsafe fn test_wasi_wrap_fopen() {
        unsafe extern "C" {
            /// Closes an open `wasi-libc` `FILE *`.
            ///
            /// # Arguments
            ///
            /// * `stream` - Open C stdio `FILE *` stream handle.
            fn fclose(stream: *mut c_void) -> c_int;
        }
        // SAFETY: Validated C strings and `fclose` on non-null `FILE *` handles.
        unsafe {
            check(
                wasi_c_compat::__wrap_fopen(core::ptr::null(), c"r".as_ptr()).is_null(),
                "fopen_null_path",
            );
            check(
                wasi_c_compat::__wrap_fopen(c"f.txt".as_ptr(), core::ptr::null()).is_null(),
                "fopen_null_mode",
            );
            for mode in [c"w", c"w+", c"a", c"r", c"r+"] {
                let fp =
                    wasi_c_compat::__wrap_fopen(c"wrap_fopen_test.txt".as_ptr(), mode.as_ptr());
                check(!fp.is_null(), "fopen_ok");
                if !fp.is_null() {
                    let _ignored = fclose(fp);
                }
            }
            check(
                wasi_c_compat::__wrap_fopen(c"wrap_missing_999.txt".as_ptr(), c"r".as_ptr())
                    .is_null(),
                "fopen_enoent",
            );
            let _ignored = rt_pal::rt_fs_create_dir(Path::new("wrap_dir_tmp"));
            let _ignored = wasi_c_compat::__wrap_fopen(c"wrap_dir_tmp".as_ptr(), c"w".as_ptr());
            let _ignored = rt_pal::rt_fs_remove_dir(Path::new("wrap_dir_tmp"));
            let _ignored = rt_pal::rt_fs_remove_file(Path::new("wrap_fopen_test.txt"));
        }
    }

    /// Exercises `fileio_abi` WASM pipes (`<`, `>`, `|`), `KEYBOARD`, ISAM tuning policies, WAL locks, and record/file locks.
    fn test_fileio_wasm_pipes_and_locks() {
        coblang_rt::fileio_abi::test_support::exercise_builtin_thunks();
        set_guest_env("COBLANG_WASM_HOST_RPC_DIR", ".coblang_host_rpc");
        test_fileio_unidirectional_pipes();
        test_fileio_bidi_and_keyboard();
        test_fileio_isam_policies();
        test_fileio_lock_contention();
    }

    /// Exercises `< cmd`, `> cmd`, and `| cmd` unidirectional `OPEN`/`CLOSE` modes and temp-write error paths.
    fn test_fileio_unidirectional_pipes() {
        let specs = [
            (10_u32, "< echo_in", 1_i32, false),
            (11, "< echo_in", 0, false),
            (12, "< echo_in", 0, true),
            (13, "> echo_out", 0, false),
            (14, "> ./no_such_local_cmd", 1, false),
            (15, "> echo_out", 1, true),
            (16, "| echo_bi_in", 0, false),
            (17, "| echo_bi_in", 0, true),
            (18, "| echo_bi_out", 1, true),
        ];
        let mut fstat = *b"00";
        // SAFETY: All wire specs and buffers are valid stack allocations.
        unsafe {
            for (id, target, mode, stage_ok) in specs {
                let raw = encode_file_connector_spec(&make_wire_spec(
                    id,
                    HirFileOrganization::LineSequential,
                    WireAssignKind::Literal(String::from(target)),
                    HirFileLockMode::Default,
                    None,
                ));
                if (id == 12 || id == 17) && stage_ok {
                    stage_next_rpc_done(0, b"PIPEIN\n", b"");
                } else if id == 11 || id == 16 {
                    advance_rpc_seq_for_timeout();
                }
                let _ignored = coblang_rt_file_open(
                    raw.as_ptr(),
                    raw.len(),
                    core::ptr::null(),
                    0,
                    mode,
                    0,
                    0,
                    0,
                    0,
                    0,
                    fstat.as_mut_ptr(),
                    0,
                );
                if id == 15 || id == 18 {
                    stage_next_rpc_done(0, b"", b"");
                }
                let _ignored =
                    coblang_rt_file_close(raw.as_ptr(), raw.len(), 0, fstat.as_mut_ptr(), 0);
            }

            set_guest_env("TMPDIR", "/nonexistent_pipe_dir_999/sub");
            for (id, target, mode, needs_rpc) in [
                (19_u32, "< echo_e1", 0_i32, true),
                (20, "> echo_e2", 1, false),
                (21, "| echo_e3", 0, true),
                (22, "| echo_e4", 1, false),
            ] {
                if needs_rpc {
                    stage_next_rpc_done(0, b"X\n", b"");
                }
                let raw = encode_file_connector_spec(&make_wire_spec(
                    id,
                    HirFileOrganization::LineSequential,
                    WireAssignKind::Literal(String::from(target)),
                    HirFileLockMode::Default,
                    None,
                ));
                let _ignored = coblang_rt_file_open(
                    raw.as_ptr(),
                    raw.len(),
                    core::ptr::null(),
                    0,
                    mode,
                    0,
                    0,
                    0,
                    0,
                    0,
                    fstat.as_mut_ptr(),
                    0,
                );
            }
            unset_guest_env("TMPDIR");
        }
    }

    /// Exercises bidirectional `| cmd` `OPEN I-O` (`WRITE` + `READ`) and `KEYBOARD` standard input `READ`.
    fn test_fileio_bidi_and_keyboard() {
        let mut fstat = *b"00";
        let mut rbuf = [b' '; 8];
        let bidi_spec = encode_file_connector_spec(&make_wire_spec(
            23,
            HirFileOrganization::LineSequential,
            WireAssignKind::Literal(String::from("| tr_cmd")),
            HirFileLockMode::Default,
            None,
        ));
        open_wire(&bidi_spec, 2, 0, &mut fstat);
        write_wire(&bidi_spec, b"HELLO   ", &mut fstat);
        write_wire(&bidi_spec, b"        ", &mut fstat);
        stage_next_rpc_done(0, b"OUT1\nOUT2\n", b"");
        read_wire(&bidi_spec, &mut rbuf, 0, Some(&mut fstat));
        read_wire(&bidi_spec, &mut rbuf, 0, Some(&mut fstat));
        close_wire(&bidi_spec, &mut fstat);

        set_virtual_stdio_enabled(true);
        feed_virtual_stdin_bytes(b"KEYLINE\n");
        let kb_spec = encode_file_connector_spec(&make_wire_spec(
            24,
            HirFileOrganization::LineSequential,
            WireAssignKind::KeyboardDevice,
            HirFileLockMode::Default,
            None,
        ));
        open_wire(&kb_spec, 0, 0, &mut fstat);
        read_wire(&kb_spec, &mut rbuf, 0, Some(&mut fstat));
        close_wire(&kb_spec, &mut fstat);
        set_virtual_stdio_enabled(false);
    }

    /// Returns the 7 `(file_id, lock_mode, sharing, batch_hint, open_mode, optionality)` ISAM policy test tuples.
    const fn isam_policy_test_combos() -> [(
        u32,
        HirFileLockMode,
        Option<HirFileSharingMode>,
        FileLockBatchHint,
        i32,
        i32,
    ); 7] {
        [
            (
                30,
                HirFileLockMode::Default,
                None,
                FileLockBatchHint::None,
                1,
                0,
            ),
            (
                31,
                HirFileLockMode::Default,
                None,
                FileLockBatchHint::None,
                2,
                0,
            ),
            (
                32,
                HirFileLockMode::Automatic,
                None,
                FileLockBatchHint::None,
                2,
                0,
            ),
            (
                33,
                HirFileLockMode::Manual,
                Some(HirFileSharingMode::AllOther),
                FileLockBatchHint::None,
                2,
                0,
            ),
            (
                34,
                HirFileLockMode::Exclusive,
                None,
                FileLockBatchHint::MassUpdate,
                2,
                0,
            ),
            (
                35,
                HirFileLockMode::Manual,
                None,
                FileLockBatchHint::BulkAddition,
                2,
                0,
            ),
            (
                36,
                HirFileLockMode::Default,
                Some(HirFileSharingMode::ReadOnly),
                FileLockBatchHint::None,
                0,
                6,
            ),
        ]
    }

    /// Exercises `resolve_isam_tuning_policies` and WAL owner lock acquisition/release across sharing & batch hints.
    fn test_fileio_isam_policies() {
        let isam_path = "wasm_cov_isam.dat";
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(isam_path));
        let _ignored = rt_pal::rt_fs_remove_file(Path::new("wasm_cov_isam.dat.wal.own"));
        let mut fstat = *b"00";
        let combos = isam_policy_test_combos();
        // SAFETY: All wire specs and record buffers are valid stack allocations.
        unsafe {
            let wal_own = Path::new("wasm_cov_isam.dat.wal.own");
            let wal_w_key = format!(
                "w:{}",
                coblang_rt::wasm_host_abi::normalize_wasm_lock_key(wal_own)
            );
            for (id, lmode, share, hint, open_mode, opt) in combos {
                let wf_name = format!("WF{id}");
                if matches!(id, 31..=33) {
                    coblang_rt_tx_enroll_file(wf_name.as_ptr(), wf_name.len(), fstat.as_mut_ptr());
                }
                let blocked_tok = if id == 33 {
                    set_wasm_guest_pid_override(9902);
                    let t = coblang_rt::wasm_host_abi::acquire_wasm_fs_flock_in(
                        Path::new(".coblang_locks"),
                        &wal_w_key,
                        true,
                    );
                    set_wasm_guest_pid_override(TEST_RPC_PID);
                    t
                } else {
                    None
                };
                if id == 32 {
                    let _ignored = rt_pal::rt_fs_write(wal_own, b"");
                }
                let mut raw = encode_file_connector_spec(&make_wire_spec(
                    id,
                    HirFileOrganization::Indexed,
                    WireAssignKind::Literal(String::from(isam_path)),
                    lmode,
                    share,
                ));
                append_wire_lock_batch_hint(&mut raw, hint);
                let _ignored = coblang_rt_file_open(
                    raw.as_ptr(),
                    raw.len(),
                    core::ptr::null(),
                    0,
                    open_mode,
                    opt,
                    0,
                    0,
                    0,
                    0,
                    fstat.as_mut_ptr(),
                    0,
                );
                if id == 30 {
                    write_wire(&raw, b"K001DATA", &mut fstat);
                    let _ignored = CBL_OC_COMMIT();
                } else if id == 32 {
                    let mut rbuf = [b' '; 8];
                    read_wire(&raw, &mut rbuf, 1, Some(&mut fstat));
                }
                close_wire(&raw, &mut fstat);
                if let Some(t) = blocked_tok {
                    coblang_rt::wasm_host_abi::release_wasm_fs_flock_in(
                        Path::new(".coblang_locks"),
                        t,
                    );
                }
                if matches!(id, 30..=33) {
                    cob_tidy();
                    set_wasm_guest_pid_override(TEST_RPC_PID);
                    with_c_abi_state(|st| st.stop_run_exit_enabled = false);
                }
            }
        }
        for p in [
            isam_path,
            "wasm_cov_isam.dat.wal",
            "wasm_cov_isam.dat.wal.own",
        ] {
            let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
        }
    }

    /// Exercises cross-PID `.coblang_locks` record-lock contention (`51`) and primary/write-gate `flock` contention (`61`).
    fn test_fileio_lock_contention() {
        let rel_path = "wasm_cov_rel.dat";
        let mut fstat = *b"00";
        let mut rbuf = [b' '; 8];
        let man_spec = encode_file_connector_spec(&make_wire_spec(
            37,
            HirFileOrganization::Relative,
            WireAssignKind::Literal(String::from(rel_path)),
            HirFileLockMode::Manual,
            Some(HirFileSharingMode::AllOther),
        ));
        open_wire(&man_spec, 1, 0, &mut fstat);
        write_wire(&man_spec, b"RELREC01", &mut fstat);
        close_wire(&man_spec, &mut fstat);

        let slot = coblang_common::RecordLockSlotOffset::from_key_bytes(b"WASM-RLOCK-0001");
        set_wasm_guest_pid_override(9901);
        let reg1 = new_os_byte_range_lock_registry(PathBuf::from(".coblang_locks"));
        let _g1 = reg1.acquire_record_lock_slot(
            Path::new(rel_path),
            coblang_common::FileConnectorId::new(1),
            slot,
        );
        set_wasm_guest_pid_override(TEST_RPC_PID);
        let reg2 = new_os_byte_range_lock_registry(PathBuf::from(".coblang_locks"));
        let denied = reg2.acquire_record_lock_slot(
            Path::new(rel_path),
            coblang_common::FileConnectorId::new(2),
            slot,
        );
        check(
            denied
                == coblang_fileio::LockOutcome::Denied(
                    coblang_common::FileStatusKind::RecordLocked51,
                ),
            "record_lock_51",
        );
        open_wire(&man_spec, 2, 0, &mut fstat);
        read_wire(&man_spec, &mut rbuf, 1, Some(&mut fstat));
        close_wire(&man_spec, &mut fstat);

        let norm_key = coblang_rt::wasm_host_abi::normalize_wasm_lock_key(Path::new(rel_path));
        for prefix in ["p", "g"] {
            set_wasm_guest_pid_override(9902);
            let tok = coblang_rt::wasm_host_abi::acquire_wasm_fs_flock_in(
                Path::new(".coblang_locks"),
                &format!("{prefix}:{norm_key}"),
                true,
            );
            set_wasm_guest_pid_override(TEST_RPC_PID);
            open_wire(&man_spec, 2, 0, &mut fstat);
            check(&fstat == b"61", "flock_conflict_61");
            if let Some(t) = tok {
                coblang_rt::wasm_host_abi::release_wasm_fs_flock_in(Path::new(".coblang_locks"), t);
            }
        }
        set_wasm_guest_pid_override(9901);
        coblang_rt::wasm_host_abi::purge_current_pid_wasm_fs_locks_in(Path::new(".coblang_locks"));
        set_wasm_guest_pid_override(TEST_RPC_PID);
        let _ignored = rt_pal::rt_fs_remove_file(Path::new(rel_path));
    }

    /// Exercises `cob_lifecycle_abi` stdio redirections, signal regimes, `BrokenPipe`, stderr tee, preload override, and live symbols.
    fn test_lifecycle_wasm_paths() {
        let _ignored = rt_pal::rt_fs_write(Path::new("lc_in.txt"), b"L1\nL2");
        with_c_abi_state(|st| {
            st.apply_argv_stderr_redirection_from_args(&[
                String::from("prog"),
                String::from("2>"),
                String::from("lc_argv_err1.txt"),
            ]);
            st.apply_argv_stderr_redirection_from_args(&[
                String::from("prog"),
                String::from("2>lc_argv_err2.txt"),
            ]);
            st.apply_argv_stderr_redirection_from_args(&[
                String::from("prog"),
                String::from("2>/nonexistent_redir_dir_999/err.txt"),
            ]);
            st.restore_redirected_stdio();
        });

        for (in_v, out_v, err_v) in [
            ("lc_in.txt", "lc_out.txt", "lc_err.txt"),
            ("/no_such_dir_999/in.txt", "+lc_out.txt", "+lc_err.txt"),
            (
                "lc_in.txt",
                "/no_such_dir_999/out.txt",
                "/no_such_dir_999/err.txt",
            ),
        ] {
            set_guest_env("COB_STDIN_FILE", in_v);
            set_guest_env("COB_STDOUT_FILE", out_v);
            set_guest_env("COB_STDERR_FILE", err_v);
            with_c_abi_state(coblang_rt::CAbiRuntimeState::apply_env_stdio_redirections);
            if in_v == "lc_in.txt" && out_v == "lc_out.txt" {
                let _l1 = try_read_wasi_redirected_stdin_line();
                let _l2 = try_read_wasi_redirected_stdin_line();
                let _ignored = HostStdoutWriter.write(b"OUT");
                let _ignored = HostStdoutWriter.flush();
                let _ignored = HostStderrWriter.write(b"ERR");
                let _ignored = HostStderrWriter.flush();
            }
        }
        unset_guest_env("COB_STDIN_FILE");
        unset_guest_env("COB_STDOUT_FILE");
        unset_guest_env("COB_STDERR_FILE");

        test_lifecycle_c_file_redirection_and_signals();
        test_lifecycle_broken_pipe_and_symbols();

        for p in [
            "lc_argv_err1.txt",
            "lc_argv_err2.txt",
            "lc_in.txt",
            "lc_out.txt",
            "lc_err.txt",
        ] {
            let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
        }
    }

    /// Exercises `cob_set_runtime_option` C `FILE *` redirections and `install_one_signal` / `restore_signal_handlers`.
    fn test_lifecycle_c_file_redirection_and_signals() {
        let _ignored = rt_pal::rt_fs_write(Path::new("lc_c_in.txt"), b"C1\nC2");
        #[cfg(target_os = "wasi")]
        // SAFETY: Opens and closes valid `wasi-libc` `FILE *` streams around `cob_set_runtime_option`.
        unsafe {
            unsafe extern "C" {
                /// Closes an open `wasi-libc` `FILE *`.
                ///
                /// # Arguments
                ///
                /// * `stream` - Open C stdio `FILE *` stream handle.
                fn fclose(stream: *mut c_void) -> c_int;
            }
            let fp_in = wasi_c_compat::__wrap_fopen(c"lc_c_in.txt".as_ptr(), c"r".as_ptr());
            let fp_out = wasi_c_compat::__wrap_fopen(c"lc_c_out.txt".as_ptr(), c"w".as_ptr());
            let fp_err = wasi_c_compat::__wrap_fopen(c"lc_c_err.txt".as_ptr(), c"w".as_ptr());
            cob_set_runtime_option(COB_SET_RUNTIME_STDIN_FILE, fp_in);
            cob_set_runtime_option(COB_SET_RUNTIME_STDOUT_FILE, fp_out);
            cob_set_runtime_option(COB_SET_RUNTIME_STDERR_FILE, fp_err);
            let _c1 = try_read_wasi_redirected_stdin_line();
            let _c2 = try_read_wasi_redirected_stdin_line();
            let _ignored = HostStdoutWriter.write(b"COUT");
            let _ignored = HostStdoutWriter.flush();
            let _ignored = HostStderrWriter.write(b"CERR");
            let _ignored = HostStderrWriter.flush();
            with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
            for fp in [fp_in, fp_out, fp_err] {
                if !fp.is_null() {
                    let _ignored = fclose(fp);
                }
            }
        }
        #[cfg(target_os = "unknown")]
        // SAFETY: `FreestandingCFile` stack instances wrap live WASI file descriptors until `restore_redirected_stdio`.
        unsafe {
            set_guest_env("COB_STDIN_FILE", "lc_c_in.txt");
            set_guest_env("COB_STDOUT_FILE", "lc_c_out.txt");
            set_guest_env("COB_STDERR_FILE", "lc_c_err.txt");
            with_c_abi_state(coblang_rt::CAbiRuntimeState::apply_env_stdio_redirections);
            unset_guest_env("COB_STDIN_FILE");
            unset_guest_env("COB_STDOUT_FILE");
            unset_guest_env("COB_STDERR_FILE");

            let fd_in = coblang_rt::wasi_pal::coblang_rt_freestanding_open(
                c"lc_c_in.txt".as_ptr(),
                c"r".as_ptr(),
            );
            let fd_out = coblang_rt::wasi_pal::coblang_rt_freestanding_open(
                c"lc_c_out.txt".as_ptr(),
                c"w".as_ptr(),
            );
            let fd_err = coblang_rt::wasi_pal::coblang_rt_freestanding_open(
                c"lc_c_err.txt".as_ptr(),
                c"w".as_ptr(),
            );
            let mut cf_in = coblang_rt::wasi_pal::FreestandingCFile {
                fd: fd_in,
                eof_flag: 0,
                err_flag: 0,
                unget_byte: -1,
            };
            let mut cf_out = coblang_rt::wasi_pal::FreestandingCFile {
                fd: fd_out,
                eof_flag: 0,
                err_flag: 0,
                unget_byte: -1,
            };
            let mut cf_err = coblang_rt::wasi_pal::FreestandingCFile {
                fd: fd_err,
                eof_flag: 0,
                err_flag: 0,
                unget_byte: -1,
            };
            cob_set_runtime_option(COB_SET_RUNTIME_STDIN_FILE, (&raw mut cf_in).cast());
            cob_set_runtime_option(COB_SET_RUNTIME_STDOUT_FILE, (&raw mut cf_out).cast());
            cob_set_runtime_option(COB_SET_RUNTIME_STDERR_FILE, (&raw mut cf_err).cast());
            let _c1 = try_read_wasi_redirected_stdin_line();
            let _c2 = try_read_wasi_redirected_stdin_line();
            let _ignored = HostStdoutWriter.write(b"COUT");
            let _ignored = HostStdoutWriter.flush();
            let _ignored = HostStderrWriter.write(b"CERR");
            let _ignored = HostStderrWriter.flush();
            with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
            cob_set_runtime_option(COB_SET_RUNTIME_STDIN_FILE, (&raw mut cf_in).cast());
            with_c_abi_state(coblang_rt::CAbiRuntimeState::restore_redirected_stdio);
            let _ignored = coblang_rt::wasi_pal::coblang_rt_freestanding_close(fd_in);
            let _ignored = coblang_rt::wasi_pal::coblang_rt_freestanding_close(fd_out);
            let _ignored = coblang_rt::wasi_pal::coblang_rt_freestanding_close(fd_err);
        }
        for p in ["lc_c_in.txt", "lc_c_out.txt", "lc_c_err.txt"] {
            let _ignored = rt_pal::rt_fs_remove_file(Path::new(p));
        }

        let h_addr = cob_sig_handler as *const () as usize;
        with_c_abi_state(|st| {
            st.install_one_signal(-1, h_addr, 0);
            let _ignored = wasi_c_compat::signal(11, core::ptr::null_mut());
            st.install_one_signal(11, h_addr, 1);
            let _ignored = wasi_c_compat::signal(11, core::ptr::null_mut());
            st.install_one_signal(11, h_addr, 0);
            st.install_one_signal(11, h_addr, 0);
            st.install_one_signal(11, h_addr, 1);
            let _ignored =
                wasi_c_compat::signal(11, (dummy_user_sig_handler as *const ()).cast_mut());
            st.install_one_signal(11, h_addr, 1);
            st.restore_signal_handlers();
        });
    }

    /// Exercises `HostStdoutWriter` `BrokenPipe`/`SIGPIPE`, stderr tee no-ops, `COB_PRE_LOAD`, and `resolve_live_symbol_root_addr`.
    fn test_lifecycle_broken_pipe_and_symbols() {
        check(
            open_stderr_tee_pipe_with(2, std::io::pipe).is_none(),
            "stderr_tee_none",
        );
        start_exception_check_stderr_tee_with(std::io::pipe);

        // SAFETY: Valid NUL-terminated literals; `cob_enter_exception_check` intercepts unresolved call failure.
        unsafe {
            with_c_abi_state(|st| st.stop_run_exit_enabled = false);
            unset_guest_env("COB_PRE_LOAD");
            let _r0 = cob_resolve(c"UNRESOLVED_MOD_A".as_ptr());
            cob_enter_exception_check(core::ptr::null_mut(), None);
            let _c0 = cob_call_checked_inner(c"UNRESOLVED_MOD_A".as_ptr(), 0, core::ptr::null());

            set_guest_env("COB_PRE_LOAD", "   ");
            cob_enter_exception_check(core::ptr::null_mut(), None);
            let _c1 = cob_call_checked_inner(c"UNRESOLVED_MOD_B".as_ptr(), 0, core::ptr::null());

            set_guest_env("COB_PRE_LOAD", "some_preload");
            cob_enter_exception_check(core::ptr::null_mut(), None);
            let _c2 = cob_call_checked_inner(c"UNRESOLVED_MOD_C".as_ptr(), 0, core::ptr::null());

            coblang_rt_core::with_global_runtime(|rt| {
                rt.display_staging_mut().clear();
                rt.display_staging_mut().push_raw(b"COB_PRE_LOAD");
                rt.flush_display_to_env_target(
                    coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
                );
                rt.display_staging_mut().push_raw(b"rt_preload");
                rt.flush_display_to_env_target(
                    coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
                );
            });
            cob_enter_exception_check(core::ptr::null_mut(), None);
            let _c3 = cob_call_checked_inner(c"UNRESOLVED_MOD_D".as_ptr(), 0, core::ptr::null());
            coblang_rt_core::with_global_runtime(|rt| {
                rt.display_staging_mut().clear();
                rt.display_staging_mut().push_raw(b"COB_PRE_LOAD");
                rt.flush_display_to_env_target(
                    coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
                );
                rt.flush_display_to_env_target(
                    coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
                );
            });
            unset_guest_env("COB_PRE_LOAD");
        }

        let target_val = *b"1234";
        let valid_slot: usize = (&raw const target_val).addr();
        let null_slot: usize = 0;
        let oob_aligned = (usize::MAX - 15) & !(size_of::<usize>() - 1);
        with_c_abi_state(|st| {
            let mk_ent = |name: &str, kind: u8, base: usize| LiveSymbolEntry {
                name: String::from(name),
                ancestors: Vec::new(),
                root_kind: kind,
                base_addr: base,
                byte_offset: 0,
                elem_len: 4,
                anylen_addr: 0,
                occurs: Vec::new(),
                attr_meta: (COB_TYPE_NUMERIC_DISPLAY, 4, 0, 0),
            };
            st.registered_symbols.insert(
                String::from("WASM_SYM_MOD"),
                vec![
                    mk_ent("VALID_PTR", 1, (&raw const valid_slot).addr()),
                    mk_ent("NULL_PTR", 1, (&raw const null_slot).addr()),
                    mk_ent("OOB_PTR", 1, oob_aligned),
                    mk_ent("MISALIGNED_PTR", 1, 3),
                    mk_ent("ZERO_BASE", 1, 0),
                    mk_ent("STATIC_ITEM", 0, (&raw const target_val).addr() + 64),
                ],
            );
        });
        check(
            lookup_live_symbol_name_by_addr((&raw const target_val).addr(), 4).as_deref()
                == Some("VALID_PTR"),
            "live_sym_valid_ptr",
        );

        #[cfg(target_os = "unknown")]
        test_host_stdout_broken_pipe_vtable();
    }

    /// Exercises `HostStdoutWriter` zero-write `BrokenPipe`, WASI `EPIPE` (`64`), other error, and `COB_SIGNAL_REGIME=2`.
    #[cfg(target_os = "unknown")]
    fn test_host_stdout_broken_pipe_vtable() {
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = false;
            st.reset();
        });
        set_virtual_stdio_enabled(false);

        let mut vt = coblang_rt::wasi_pal::default_wasi_syscall_vtable();
        vt.fd_write = mock_write_zero;
        coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
            unset_guest_env("COB_SIGNAL_REGIME");
            let _ignored = HostStdoutWriter.write(b"");
            check(
                HostStdoutWriter.write(b"X").is_err(),
                "stdout_zero_broken_pipe",
            );
        });

        vt.fd_write = mock_write_epipe;
        coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
            unset_guest_env("COB_SIGNAL_REGIME");
            check(HostStdoutWriter.write(b"X").is_err(), "stdout_epipe");
            set_guest_env("COB_SIGNAL_REGIME", "2");
            check(HostStdoutWriter.write(b"X").is_err(), "stdout_epipe_reg2");
            unset_guest_env("COB_SIGNAL_REGIME");
        });

        vt.fd_write = mock_rw_fail;
        coblang_rt::wasi_pal::with_wasi_syscall_vtable(vt, &mut || {
            check(HostStdoutWriter.write(b"X").is_err(), "stdout_ebadf");
        });
    }

    /// Comprehensive unit-test suite for `wasi_pal.rs` (`wasm32-unknown-unknown` & `wasm64-unknown-unknown`).
    #[cfg(target_os = "unknown")]
    mod wasi_pal_tests {
        use super::{Path, SeekFrom, c_int, check};
        use coblang_fileio::{
            FilePresence, HostFsDelegate as _, StorageBackend as _, StorageOpenRequest,
            VirtualFsBackend as _,
        };
        use coblang_rt::wasi_pal::{
            self, WasiPalVfs, WasiStderrWriter, WasiStdinReader, WasiStdoutWriter,
            default_wasi_syscall_vtable, with_wasi_syscall_vtable,
        };
        use std::ffi::c_char;
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

        /// Configurable errno returned by generic failing mock syscalls.
        static MOCK_ERRNO: AtomicI32 = AtomicI32::new(44);
        /// Call counter used by stateful multi-step mock syscalls.
        static MOCK_STEP: AtomicU32 = AtomicU32::new(0);

        /// Mock `path_open` failing with WASI `EACCES` (`2`).
        ///
        /// # Arguments
        ///
        /// * `_req` - Unused open request descriptor.
        ///
        /// # Safety
        ///
        /// Safe for any request value (no pointer dereference).
        const unsafe fn mock_open_err(_req: wasi_pal::WasiPathOpenReq) -> i32 {
            2
        }

        /// Mock `path_filestat_get` returning [`MOCK_ERRNO`].
        ///
        /// # Arguments
        ///
        /// * `_dfd` - Unused directory fd.
        /// * `_fl` - Unused lookup flags.
        /// * `_p` - Unused path pointer.
        /// * `_l` - Unused path length.
        /// * `_b` - Unused filestat buffer pointer.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments (no pointer dereference).
        unsafe extern "C" fn mock_stat_err(_dfd: i32, _fl: u32, _p: u32, _l: u32, _b: u32) -> i32 {
            MOCK_ERRNO.load(Ordering::SeqCst)
        }

        /// Mock `fd_prestat_get` for preopen discovery variant A.
        ///
        /// # Arguments
        ///
        /// * `fd` - Candidate preopen descriptor.
        /// * `buf` - 32-bit address of 8-byte `prestat` buffer.
        ///
        /// # Safety
        ///
        /// `buf` must reference 8 writable bytes in linear memory.
        unsafe extern "C" fn mock_prestat_a(fd: i32, buf: u32) -> i32 {
            let (tag, len): (u8, u32) = match fd {
                3 | 4 => (0, 1),
                5 => (0, 5),
                6 | 8 => (0, 6),
                7 => (1, 4),
                _ => return 8,
            };
            // SAFETY: `buf` points to 8 bytes in `WASI_BOUNCE.scalars`.
            let out = unsafe { core::slice::from_raw_parts_mut(buf as usize as *mut u8, 8) };
            out.fill(0);
            if let Some(t) = out.first_mut() {
                *t = tag;
            }
            if let Some(sz) = out.get_mut(4..8) {
                sz.copy_from_slice(&len.to_le_bytes());
            }
            0
        }

        /// Mock `fd_prestat_dir_name` for preopen discovery variant A.
        ///
        /// # Arguments
        ///
        /// * `fd` - Preopen descriptor.
        /// * `ptr` - 32-bit destination buffer address.
        /// * `cap` - Destination byte length.
        ///
        /// # Safety
        ///
        /// `ptr` must reference `cap` writable bytes in linear memory.
        unsafe extern "C" fn mock_dirname_a(fd: i32, ptr: u32, cap: u32) -> i32 {
            let bytes: &[u8] = match fd {
                3 => b"/",
                4 => b".",
                5 => b"/tmp\0",
                6 => b"/work/",
                _ => return 28,
            };
            // SAFETY: `ptr` points to `WASI_BOUNCE.path_a[..cap]`.
            let dst =
                unsafe { core::slice::from_raw_parts_mut(ptr as usize as *mut u8, cap as usize) };
            dst.copy_from_slice(bytes.get(..dst.len()).unwrap_or(&[]));
            0
        }

        /// Mock `fd_prestat_get` for preopen discovery variant B.
        ///
        /// # Arguments
        ///
        /// * `fd` - Candidate preopen descriptor.
        /// * `buf` - 32-bit address of 8-byte `prestat` buffer.
        ///
        /// # Safety
        ///
        /// `buf` must reference 8 writable bytes in linear memory.
        unsafe extern "C" fn mock_prestat_b(fd: i32, buf: u32) -> i32 {
            let len: u32 = match fd {
                3 => 5,
                4 => 9,
                5 => 0,
                _ => return 8,
            };
            // SAFETY: `buf` points to 8 bytes in `WASI_BOUNCE.scalars`.
            let out = unsafe { core::slice::from_raw_parts_mut(buf as usize as *mut u8, 8) };
            out.fill(0);
            if let Some(sz) = out.get_mut(4..8) {
                sz.copy_from_slice(&len.to_le_bytes());
            }
            0
        }

        /// Mock `fd_prestat_dir_name` for preopen discovery variant B.
        ///
        /// # Arguments
        ///
        /// * `fd` - Preopen descriptor.
        /// * `ptr` - 32-bit destination buffer address.
        /// * `cap` - Destination byte length.
        ///
        /// # Safety
        ///
        /// `ptr` must reference `cap` writable bytes in linear memory.
        unsafe extern "C" fn mock_dirname_b(fd: i32, ptr: u32, cap: u32) -> i32 {
            let bytes: &[u8] = match fd {
                3 => b"/work",
                4 => b"/work/sub",
                5 => b"",
                _ => return 8,
            };
            // SAFETY: `ptr` points to `WASI_BOUNCE.path_a[..cap]`.
            let dst =
                unsafe { core::slice::from_raw_parts_mut(ptr as usize as *mut u8, cap as usize) };
            dst.copy_from_slice(bytes.get(..dst.len()).unwrap_or(&[]));
            0
        }

        /// Mock `fd_prestat_get` for preopen discovery variant C (`fd 3 = ""`).
        ///
        /// # Arguments
        ///
        /// * `fd` - Candidate preopen descriptor.
        /// * `buf` - 32-bit address of 8-byte `prestat` buffer.
        ///
        /// # Safety
        ///
        /// `buf` must reference 8 writable bytes in linear memory.
        unsafe extern "C" fn mock_prestat_c(fd: i32, buf: u32) -> i32 {
            if fd != 3 {
                return 8;
            }
            // SAFETY: `buf` points to 8 bytes in `WASI_BOUNCE.scalars`.
            let out = unsafe { core::slice::from_raw_parts_mut(buf as usize as *mut u8, 8) };
            out.fill(0);
            0
        }

        /// Mock `fd_prestat_dir_name` for preopen discovery variant C.
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused preopen descriptor.
        /// * `_ptr` - Unused destination buffer.
        /// * `_cap` - Unused byte length.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments (no pointer dereference).
        const unsafe extern "C" fn mock_dirname_c(_fd: i32, _ptr: u32, _cap: u32) -> i32 {
            0
        }

        /// Stateful mock `fd_readdir` exercising multi-page pagination, `"."`/`".."`/`""`, truncated names, and errors.
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused directory descriptor.
        /// * `buf_p` - 32-bit destination buffer address.
        /// * `buf_len` - Destination buffer byte capacity.
        /// * `_cookie` - Unused directory cookie.
        /// * `used_p` - 32-bit address receiving bytes populated.
        ///
        /// # Safety
        ///
        /// `buf_p` must reference `buf_len` writable bytes and `used_p` 4 writable aligned bytes.
        unsafe extern "C" fn mock_readdir(
            _fd: i32,
            buf_p: u32,
            buf_len: u32,
            _cookie: u64,
            used_p: u32,
        ) -> i32 {
            let step = MOCK_STEP.fetch_add(1, Ordering::SeqCst);
            // SAFETY: `buf_p[..buf_len]` and `used_p[..4]` reside in `WASI_BOUNCE`.
            let dst = unsafe {
                core::slice::from_raw_parts_mut(buf_p as usize as *mut u8, buf_len as usize)
            };
            if step == 0 {
                dst.fill(0);
                let mut cur = 0_usize;
                for (idx, name) in [(1_u64, &b"."[..]), (2, b".."), (3, b""), (4, b"f1")] {
                    if let Some(h) = dst.get_mut(cur..cur + 8) {
                        h.copy_from_slice(&idx.to_le_bytes());
                    }
                    let nlen = u32::try_from(name.len()).unwrap_or(0);
                    if let Some(l) = dst.get_mut(cur + 16..cur + 20) {
                        l.copy_from_slice(&nlen.to_le_bytes());
                    }
                    if let Some(nb) = dst.get_mut(cur + 24..cur + 24 + name.len()) {
                        nb.copy_from_slice(name);
                    }
                    cur += 24 + name.len();
                }
                if let Some(l) = dst.get_mut(cur + 16..cur + 20) {
                    l.copy_from_slice(&70_000_u32.to_le_bytes());
                }
                // SAFETY: `used_p` points to `WASI_BOUNCE.scalars[..4]`.
                unsafe {
                    *(used_p as usize as *mut u32) = buf_len;
                }
                0
            } else if step == 1 {
                dst.fill(0);
                if let Some(l) = dst.get_mut(16..20) {
                    l.copy_from_slice(&70_000_u32.to_le_bytes());
                }
                // SAFETY: `used_p` points to `WASI_BOUNCE.scalars[..4]`.
                unsafe {
                    *(used_p as usize as *mut u32) = buf_len;
                }
                0
            } else if step == 2 {
                dst.fill(0);
                if let Some(l) = dst.get_mut(16..20) {
                    l.copy_from_slice(&100_u32.to_le_bytes());
                }
                // SAFETY: `used_p` points to `WASI_BOUNCE.scalars[..4]`.
                unsafe {
                    *(used_p as usize as *mut u32) = 30;
                }
                0
            } else {
                28
            }
        }

        /// Stateful mock `fd_write` performing two 2-byte short writes followed by a 0-byte `WriteZero`.
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused descriptor.
        /// * `_iovs` - Unused iovecs pointer.
        /// * `_len` - Unused iovec count.
        /// * `nwritten_p` - 32-bit address receiving written byte count.
        ///
        /// # Safety
        ///
        /// `nwritten_p` must reference 4 writable aligned bytes.
        unsafe extern "C" fn mock_short_write(
            _fd: i32,
            _iovs: u32,
            _len: u32,
            nwritten_p: u32,
        ) -> i32 {
            let s = MOCK_STEP.fetch_add(1, Ordering::SeqCst);
            let n: u32 = if s < 2 { 2 } else { 0 };
            // SAFETY: `nwritten_p` points to `WASI_BOUNCE.scalars[..4]`.
            unsafe {
                *(nwritten_p as usize as *mut u32) = n;
            }
            0
        }

        /// Mock `fd_filestat_get` returning WASI `EBADF` (`8`).
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused descriptor.
        /// * `_buf` - Unused filestat buffer.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments.
        const unsafe extern "C" fn mock_fstat_fail(_fd: i32, _buf: u32) -> i32 {
            8
        }

        /// Stateful mock `fd_read` returning 2 bytes once and WASI `EIO` (`29`) thereafter.
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused descriptor.
        /// * `_iovs` - Unused iovecs pointer.
        /// * `_len` - Unused iovec count.
        /// * `nread_p` - 32-bit address receiving read byte count.
        ///
        /// # Safety
        ///
        /// `nread_p` must reference 4 writable aligned bytes.
        unsafe extern "C" fn mock_read_then_err(
            _fd: i32,
            _iovs: u32,
            _len: u32,
            nread_p: u32,
        ) -> i32 {
            if MOCK_STEP.fetch_add(1, Ordering::SeqCst) == 0 {
                // SAFETY: `nread_p` points to `WASI_BOUNCE.scalars[..4]`.
                unsafe {
                    *(nread_p as usize as *mut u32) = 2;
                }
                0
            } else {
                29
            }
        }

        /// Mock `fd_filestat_set_size` returning WASI `ENOSYS` (`52`).
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused descriptor.
        /// * `_sz` - Unused target size.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments.
        const unsafe extern "C" fn mock_set_size_err(_fd: i32, _sz: u64) -> i32 {
            52
        }

        /// Stateful mock `args_sizes_get` / `environ_sizes_get` covering error, empty, `> 64 KiB`, and valid counts.
        ///
        /// # Arguments
        ///
        /// * `cnt_p` - 32-bit address receiving entry count.
        /// * `sz_p` - 32-bit address receiving byte size.
        ///
        /// # Safety
        ///
        /// `cnt_p` and `sz_p` must reference 4 writable aligned bytes each.
        unsafe extern "C" fn mock_sizes(cnt_p: u32, sz_p: u32) -> i32 {
            let s = MOCK_STEP.fetch_add(1, Ordering::SeqCst);
            let (cnt, sz): (u32, u32) = match s {
                0 => return 28,
                1 => (0, 0),
                2 => (1, 70_000),
                _ => (3, 24),
            };
            // SAFETY: `cnt_p` and `sz_p` point into `WASI_BOUNCE.scalars[..8]`.
            unsafe {
                *(cnt_p as usize as *mut u32) = cnt;
                *(sz_p as usize as *mut u32) = sz;
            }
            0
        }

        /// Stateful mock `args_get` / `environ_get` covering failure and NUL-delimited string decoding.
        ///
        /// # Arguments
        ///
        /// * `_ptrs_p` - Unused pointer-table address.
        /// * `buf_p` - 32-bit address receiving 24 string bytes.
        ///
        /// # Safety
        ///
        /// `buf_p` must reference 24 writable bytes.
        unsafe extern "C" fn mock_get(_ptrs_p: u32, buf_p: u32) -> i32 {
            if MOCK_STEP.load(Ordering::SeqCst) == 4 {
                return 28;
            }
            let payload = b"A=1\0=skip\0NOEQ\0EXTRA\0\0\0\0";
            // SAFETY: `buf_p` points into `WASI_BOUNCE.bytes` with 24 reserved bytes.
            let dst = unsafe { core::slice::from_raw_parts_mut(buf_p as usize as *mut u8, 24) };
            dst.copy_from_slice(payload);
            0
        }

        /// Mock `clock_time_get` returning WASI `EINVAL` (`28`).
        ///
        /// # Arguments
        ///
        /// * `_id` - Unused clock ID.
        /// * `_prec` - Unused precision.
        /// * `_out` - Unused timestamp pointer.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments.
        const unsafe extern "C" fn mock_clock_err(_id: u32, _prec: u64, _out: u32) -> i32 {
            28
        }

        /// Stateful `poll_oneoff` testing `rc != 0`, timer event, fd error event, and fd ready event.
        ///
        /// # Arguments
        ///
        /// * `_in_p` - Unused subscription buffer.
        /// * `out_p` - 32-bit address of 32-byte `event_t` buffer.
        /// * `_nsubs` - Unused subscription count.
        /// * `nev_p` - 32-bit address receiving event count.
        ///
        /// # Safety
        ///
        /// `out_p` must reference 32 writable bytes and `nev_p` 4 writable aligned bytes.
        unsafe extern "C" fn mock_poll_all(_in_p: u32, out_p: u32, _nsubs: u32, nev_p: u32) -> i32 {
            let s = MOCK_STEP.fetch_add(1, Ordering::SeqCst);
            if s == 0 {
                return 28;
            }
            // SAFETY: `out_p` (`32` bytes) and `nev_p` (`4` bytes) reside in `WASI_BOUNCE`.
            let ev = unsafe { core::slice::from_raw_parts_mut(out_p as usize as *mut u8, 32) };
            ev.fill(0);
            let (ud, err): (u64, u16) = match s {
                1 => (2, 0),
                2 => (1, 8),
                _ => (1, 0),
            };
            if let Some(u) = ev.get_mut(..8) {
                u.copy_from_slice(&ud.to_le_bytes());
            }
            if let Some(e) = ev.get_mut(8..10) {
                e.copy_from_slice(&err.to_le_bytes());
            }
            // SAFETY: `nev_p` points to `WASI_BOUNCE.scalars[..4]`.
            unsafe {
                *(nev_p as usize as *mut u32) = 1;
            }
            0
        }

        /// Mock `fd_read` returning WASI `EIO` (`29`).
        ///
        /// # Arguments
        ///
        /// * `_fd` - Unused descriptor.
        /// * `_iov` - Unused iovec pointer.
        /// * `_l` - Unused iovec count.
        /// * `_n` - Unused byte-count pointer.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments.
        const unsafe extern "C" fn mock_read_eio(_fd: i32, _iov: u32, _l: u32, _n: u32) -> i32 {
            29
        }

        /// Mock `args_sizes_get` failing so `host_args()` returns an empty vector.
        ///
        /// # Arguments
        ///
        /// * `_c` - Unused count pointer.
        /// * `_s` - Unused size pointer.
        ///
        /// # Safety
        ///
        /// Safe for any scalar arguments.
        const unsafe extern "C" fn mock_no_args(_c: u32, _s: u32) -> i32 {
            28
        }

        /// Dummy C `main(arg_count, arg_ptrs)` invoked by `coblang_rt_freestanding_invoke_main`.
        ///
        /// # Arguments
        ///
        /// * `arg_count` - Argument count.
        /// * `arg_ptrs` - Argument pointer vector.
        ///
        /// # Safety
        ///
        /// Safe for any `arg_count` and `arg_ptrs` (checks nullness without dereferencing).
        const unsafe extern "C" fn dummy_c_main(
            arg_count: c_int,
            arg_ptrs: *mut *mut c_char,
        ) -> c_int {
            if arg_count > 0 && !arg_ptrs.is_null() {
                42
            } else {
                -1
            }
        }

        /// Entrypoint exercising 100% of `wasi_pal.rs` functions, lines, regions, and branches.
        pub(super) fn run_all_wasi_pal_tests() {
            let dbg = format!("{:?}", default_wasi_syscall_vtable());
            check(dbg == "WasiSyscallVtable", "vtable_debug");

            test_errno_mappings_and_preopens();
            test_cwd_and_path_resolution();
            test_low_level_fd_and_fs_ops();
            test_readdir_and_mock_fs_edges();
            test_args_env_clock_and_poll();
            test_vfs_and_storage_backend();
            test_freestanding_c_stdio_and_fs();
            test_freestanding_c_heap();
        }

        /// Exercises all WASI-to-`io::Error` and WASI-to-POSIX errno arms plus `discover_preopen_state`.
        fn test_errno_mappings_and_preopens() {
            let mut vt = default_wasi_syscall_vtable();
            vt.path_filestat_get = mock_stat_err;
            for code in [
                2, 6, 8, 17, 20, 24, 27, 28, 31, 44, 51, 52, 54, 55, 63, 64, 66, 73, 76, 999,
            ] {
                MOCK_ERRNO.store(code, Ordering::SeqCst);
                with_wasi_syscall_vtable(vt, &mut || {
                    check(
                        wasi_pal::fs_stat(Path::new("err_probe")).is_err(),
                        "errno_map",
                    );
                });
            }

            let mut pvt = default_wasi_syscall_vtable();
            pvt.fd_prestat_get = mock_prestat_a;
            pvt.fd_prestat_dir_name = mock_dirname_a;
            with_wasi_syscall_vtable(pvt, &mut || {
                let (dot, abs, cwd) = wasi_pal::probe_preopens_for_test();
                check(
                    dot == Some(3) && abs.len() == 2 && cwd == "/work",
                    "preopen_a",
                );
            });

            pvt.fd_prestat_get = mock_prestat_b;
            pvt.fd_prestat_dir_name = mock_dirname_b;
            with_wasi_syscall_vtable(pvt, &mut || {
                let (dot, abs, cwd) = wasi_pal::probe_preopens_for_test();
                check(
                    dot == Some(3) && abs.len() == 2 && cwd == "/work",
                    "preopen_b",
                );
            });

            pvt.fd_prestat_get = mock_prestat_c;
            pvt.fd_prestat_dir_name = mock_dirname_c;
            with_wasi_syscall_vtable(pvt, &mut || {
                let (dot, _, cwd) = wasi_pal::probe_preopens_for_test();
                check(dot == Some(3) && cwd == "/", "preopen_c");
            });
        }

        /// Exercises `resolve_initial_virtual_cwd`, `set_current_dir`, `normalize_lexical_path`, and `resolve_preopen_target`.
        fn test_cwd_and_path_resolution() {
            let saved_pwd = wasi_pal::env_var("PWD");
            wasi_pal::set_env("PWD", "/custom_pwd");
            check(
                wasi_pal::resolve_initial_cwd_for_test() == Path::new("/custom_pwd"),
                "pwd_custom",
            );
            wasi_pal::set_env("PWD", "   ");
            let _fallback1 = wasi_pal::resolve_initial_cwd_for_test();
            wasi_pal::unset_env("PWD");
            let _fallback2 = wasi_pal::resolve_initial_cwd_for_test();
            if let Some(p) = saved_pwd {
                wasi_pal::set_env("PWD", &p);
            }

            let orig = wasi_pal::current_dir();
            let _ignored = wasi_pal::fs_create_dir(Path::new("cwd_sub"));
            check(
                wasi_pal::set_current_dir(Path::new("cwd_sub")).is_ok(),
                "chdir_rel",
            );
            check(
                wasi_pal::set_current_dir(Path::new("/no_such_wasi_dir_999")).is_err(),
                "chdir_missing",
            );
            check(
                wasi_pal::set_current_dir(Path::new("/tmp")).is_ok(),
                "chdir_tmp",
            );
            let _ignored = wasi_pal::fs_write(Path::new("rel_in_tmp.txt"), b"T");
            check(wasi_pal::fs_exists(Path::new("/tmp")), "exists_slash_tmp");
            check(
                wasi_pal::fs_exists(Path::new("/tmp/rel_in_tmp.txt")),
                "exists_tmp_child",
            );
            let _ignored = wasi_pal::fs_remove_file(Path::new("/tmp/rel_in_tmp.txt"));
            check(wasi_pal::fs_is_dir(Path::new("/")), "root_slash_is_dir");
            let _unmatched = wasi_pal::fs_exists(Path::new("/unmatched_abs_999/file.txt"));
            let _lex1 = wasi_pal::fs_exists(Path::new(""));
            let _lex2 = wasi_pal::fs_exists(Path::new("a/./b/../.."));
            let _lex3 = wasi_pal::fs_exists(Path::new("../up_rel"));
            let _lex4 = wasi_pal::fs_exists(Path::new("/../../up_abs"));

            let _ignored = wasi_pal::set_current_dir(Path::new("/"));
            let _ignored = wasi_pal::fs_remove_dir(Path::new("cwd_sub"));
            let _ignored = wasi_pal::set_current_dir(&orig);
            let _lex_rel_up = wasi_pal::fs_exists(Path::new("../up_rel"));
            let _tmp_other = wasi_pal::fs_exists(Path::new("/tmp_other/file.txt"));

            let huge = "a".repeat(4100);
            let huge_p = Path::new(&huge);
            check(
                wasi_pal::fs_stat(huge_p).is_err(),
                "stage_low_path_too_long",
            );
            check(wasi_pal::wasi_open_path(huge_p, 0, 0).is_err(), "open_huge");
            check(wasi_pal::fs_create_dir(huge_p).is_err(), "mkdir_huge");
            check(
                wasi_pal::fs_create_dir_all(huge_p).is_err(),
                "mkdir_all_huge",
            );
            check(wasi_pal::fs_remove_file(huge_p).is_err(), "rm_huge");
            check(wasi_pal::fs_remove_dir(huge_p).is_err(), "rmdir_huge");
            check(
                wasi_pal::fs_rename(huge_p, Path::new("b")).is_err(),
                "ren_huge1",
            );
            check(
                wasi_pal::fs_rename(Path::new("a"), huge_p).is_err(),
                "ren_huge2",
            );
        }

        ///Entrypoint helper exercising low-level FD operations and `fs_*` file/dir helpers.
        fn test_low_level_fd_and_fs_ops() {
            wasi_pal::wasi_close_fd(2);
            let mut empty = [];
            check(
                wasi_pal::wasi_fd_read(0, &mut empty).ok() == Some(0),
                "fd_read_empty",
            );
            check(
                wasi_pal::wasi_fd_write_all(1, b"").is_ok(),
                "fd_write_empty",
            );
            check(
                wasi_pal::wasi_fd_seek(3, SeekFrom::Start(u64::MAX)).is_err(),
                "fd_seek_overflow",
            );
            check(
                wasi_pal::wasi_fd_seek(9999, SeekFrom::Current(0)).is_err(),
                "fd_seek_err",
            );
            check(wasi_pal::wasi_fd_sync(9999).is_err(), "fd_sync_err");
            check(wasi_pal::fd_stat(9999).is_err(), "fd_stat_err");

            let p = Path::new("wasi_pal_crud.bin");
            check(wasi_pal::fs_write(p, b"01234567").is_ok(), "fs_write");
            check(
                wasi_pal::fs_is_file(p) && !wasi_pal::fs_is_dir(p),
                "fs_is_file",
            );
            check(
                wasi_pal::fs_write_create_new(p, b"X").is_err(),
                "create_new_exists",
            );
            let p_excl = Path::new("wasi_pal_excl.bin");
            let _ignored = wasi_pal::fs_remove_file(p_excl);
            check(
                wasi_pal::fs_write_create_new(p_excl, b"NEW").is_ok(),
                "create_new_ok",
            );
            check(
                wasi_pal::fs_append(p_excl, b"!").ok() == Some(4),
                "fs_append",
            );
            check(
                wasi_pal::fs_append(Path::new("/no_dir_999/a"), b"x").is_err(),
                "fs_append_err",
            );
            check(
                wasi_pal::fs_read_to_string(p_excl).ok().as_deref() == Some("NEW!"),
                "read_str",
            );
            check(
                wasi_pal::fs_read_to_string(Path::new("no_such_str.txt")).is_err(),
                "read_str_missing",
            );
            let _ignored = wasi_pal::fs_write(p_excl, &[0xFF]);
            check(
                wasi_pal::fs_read_to_string(p_excl).is_err(),
                "read_str_utf8_err",
            );

            if let Ok(fd) = wasi_pal::wasi_open_path(p, 0, 0) {
                check(
                    wasi_pal::wasi_fd_seek(fd, SeekFrom::Start(2)).ok() == Some(2),
                    "seek_s",
                );
                check(
                    wasi_pal::wasi_fd_seek(fd, SeekFrom::Current(1)).ok() == Some(3),
                    "seek_c",
                );
                check(
                    wasi_pal::wasi_fd_seek(fd, SeekFrom::End(-1)).ok() == Some(7),
                    "seek_e",
                );
                let _ignored = wasi_pal::wasi_fd_sync(fd);
                wasi_pal::wasi_close_fd(fd);
            }
            test_fs_resize_copy_and_dirs(p, p_excl);
        }

        /// Exercises `fs_set_len`, `fs_copy`, `fs_create_dir*`, `fs_remove_dir`, and `fs_rename`.
        ///
        /// # Arguments
        ///
        /// * `p` - Primary scratch file path.
        /// * `p_excl` - Secondary scratch file path.
        fn test_fs_resize_copy_and_dirs(p: &Path, p_excl: &Path) {
            check(wasi_pal::fs_set_len(p, 0).is_ok(), "set_len_0");
            check(wasi_pal::fs_set_len(p, 16).is_ok(), "set_len_16");
            check(
                wasi_pal::fs_set_len(Path::new("/no_dir_999/f"), 4).is_err(),
                "set_len_open_err",
            );
            check(wasi_pal::fs_copy(p, p_excl).ok() == Some(16), "fs_copy_ok");
            check(
                wasi_pal::fs_copy(Path::new("missing_cp.bin"), p_excl).is_err(),
                "fs_copy_read_err",
            );
            check(
                wasi_pal::fs_copy(p, Path::new("/no_dir_999/out.bin")).is_err(),
                "fs_copy_write_err",
            );

            check(wasi_pal::fs_create_dir(Path::new(".")).is_ok(), "mkdir_dot");
            check(
                wasi_pal::fs_create_dir_all(Path::new(".")).is_ok(),
                "mkdir_all_dot",
            );
            check(
                wasi_pal::fs_create_dir_all(Path::new("wp_d1/d2")).is_ok(),
                "mkdir_all_nested",
            );
            check(
                wasi_pal::fs_create_dir_all(Path::new("wp_d1/d2")).is_ok(),
                "mkdir_all_idem",
            );
            check(
                wasi_pal::fs_create_dir(Path::new("wp_d1")).is_err(),
                "mkdir_exists_err",
            );
            check(
                wasi_pal::fs_create_dir_all(p).is_err(),
                "mkdir_all_file_conflict",
            );
            check(
                wasi_pal::fs_remove_dir(Path::new("wp_d1")).is_err(),
                "rmdir_nonempty_err",
            );
            check(
                wasi_pal::fs_remove_dir(Path::new("wp_d1/d2")).is_ok(),
                "rmdir_d2",
            );
            check(
                wasi_pal::fs_remove_dir(Path::new("wp_d1")).is_ok(),
                "rmdir_d1",
            );
            check(
                wasi_pal::fs_rename(Path::new("missing_ren_src"), Path::new("dst")).is_err(),
                "rename_err",
            );
            let _ignored = wasi_pal::fs_remove_file(p);
            let _ignored = wasi_pal::fs_remove_file(p_excl);
        }

        /// Exercises `fs_read_dir` pagination/edge cases and fault-injected `fs_read`, `wasi_fd_write_all`, and `fs_set_len`.
        fn test_readdir_and_mock_fs_edges() {
            let _ignored = wasi_pal::fs_create_dir(Path::new("wp_rdir"));
            let _ignored = wasi_pal::fs_write(Path::new("wp_rdir/a.txt"), b"a");
            check(wasi_pal::fs_read_dir(Path::new(".")).is_ok(), "readdir_dot");
            check(
                wasi_pal::fs_read_dir(Path::new("wp_rdir")).is_ok(),
                "readdir_sub",
            );
            check(
                wasi_pal::fs_read_dir(Path::new("wp_no_such_dir")).is_err(),
                "readdir_open_err",
            );
            let _ignored = wasi_pal::fs_remove_file(Path::new("wp_rdir/a.txt"));
            let _ignored = wasi_pal::fs_remove_dir(Path::new("wp_rdir"));

            let _ignored = wasi_pal::fs_create_dir(Path::new("wp_mock_dir"));
            MOCK_STEP.store(0, Ordering::SeqCst);
            let mut vt = default_wasi_syscall_vtable();
            vt.fd_readdir = mock_readdir;
            with_wasi_syscall_vtable(vt, &mut || {
                let list = wasi_pal::fs_read_dir(Path::new(".")).unwrap_or_default();
                check(list.len() == 1, "mock_readdir_multipage");
                let list2 = wasi_pal::fs_read_dir(Path::new(".")).unwrap_or_default();
                check(list2.is_empty(), "mock_readdir_short_end");
                check(
                    wasi_pal::fs_read_dir(Path::new("wp_mock_dir")).is_err(),
                    "mock_readdir_err_close_after",
                );
            });
            let _ignored = wasi_pal::fs_remove_dir(Path::new("wp_mock_dir"));

            MOCK_STEP.store(0, Ordering::SeqCst);
            let mut wvt = default_wasi_syscall_vtable();
            wvt.fd_write = mock_short_write;
            with_wasi_syscall_vtable(wvt, &mut || {
                check(
                    wasi_pal::wasi_fd_write_all(1, b"ABCD").is_ok(),
                    "short_write_ok",
                );
                check(
                    wasi_pal::wasi_fd_write_all(1, b"XY").is_err(),
                    "write_zero_err",
                );
            });

            let tmp_f = Path::new("wp_mid_read.bin");
            let _ignored = wasi_pal::fs_write(tmp_f, b"hello");
            let mut ovt = default_wasi_syscall_vtable();
            ovt.path_open = mock_open_err;
            with_wasi_syscall_vtable(ovt, &mut || {
                check(
                    (super::rt_pal::rt_pal_dynload_fs_probe().read_prefix4)(tmp_f).is_none(),
                    "prefix4_open_err",
                );
            });
            MOCK_STEP.store(0, Ordering::SeqCst);
            let mut rvt = default_wasi_syscall_vtable();
            rvt.fd_filestat_get = mock_fstat_fail;
            rvt.fd_read = mock_read_then_err;
            rvt.fd_filestat_set_size = mock_set_size_err;
            with_wasi_syscall_vtable(rvt, &mut || {
                check(wasi_pal::fs_read(tmp_f).is_err(), "fs_read_mid_err");
                check(
                    wasi_pal::fs_set_len(tmp_f, 32).is_err(),
                    "fs_set_len_syscall_err",
                );
            });
            let _ignored = wasi_pal::fs_remove_file(tmp_f);
        }

        /// Exercises `host_args`, `load_host_environ_map`, `set_env`/`unset_env`, clocks, sleeps, and `poll_fd_read_ready`.
        fn test_args_env_clock_and_poll() {
            let mut vt = default_wasi_syscall_vtable();
            vt.args_sizes_get = mock_sizes;
            vt.args_get = mock_get;
            MOCK_STEP.store(0, Ordering::SeqCst);
            with_wasi_syscall_vtable(vt, &mut || {
                for _ in 0..5 {
                    let _a = wasi_pal::host_args();
                }
            });

            vt = default_wasi_syscall_vtable();
            vt.environ_sizes_get = mock_sizes;
            vt.environ_get = mock_get;
            MOCK_STEP.store(0, Ordering::SeqCst);
            with_wasi_syscall_vtable(vt, &mut || {
                for _ in 0..4 {
                    let _m = wasi_pal::probe_host_environ_for_test();
                }
                let m = wasi_pal::probe_host_environ_for_test();
                check(m.get("A") == Some(&Some(String::from("1"))), "mock_env_a");
            });

            wasi_pal::set_env("", "x");
            wasi_pal::set_env("BAD=KEY", "x");
            wasi_pal::set_env("BAD\0KEY", "x");
            wasi_pal::set_env("GOOD_WASI_KEY", "val");
            check(
                wasi_pal::env_var("GOOD_WASI_KEY").as_deref() == Some("val"),
                "env_set_ok",
            );
            wasi_pal::unset_env("GOOD_WASI_KEY");
            check(wasi_pal::env_var("GOOD_WASI_KEY").is_none(), "env_unset_ok");

            wasi_pal::sleep_ms(0);
            let _rt = wasi_pal::clock_realtime_unix_timestamp();
            let _mm = wasi_pal::monotonic_ms();

            let mut cvt = default_wasi_syscall_vtable();
            cvt.clock_time_get = mock_clock_err;
            cvt.poll_oneoff = mock_poll_all;
            MOCK_STEP.store(0, Ordering::SeqCst);
            with_wasi_syscall_vtable(cvt, &mut || {
                check(wasi_pal::clock_ns(0) == 0, "clock_err_zero");
                check(!wasi_pal::poll_fd_read_ready(0, 5), "poll_rc_err");
                check(!wasi_pal::poll_fd_read_ready(0, 5), "poll_timer_ev");
                check(!wasi_pal::poll_fd_read_ready(0, -1), "poll_fd_err_ev");
                check(wasi_pal::poll_fd_read_ready(0, 0), "poll_fd_ready_ok");
            });
        }

        /// Exercises `WasiStdoutWriter`, `WasiStderrWriter`, `WasiStdinReader`, `WasiPalVfs`, `HostFsDelegate`, and `StorageBackend`.
        fn test_vfs_and_storage_backend() {
            let _ignored = WasiStdoutWriter.write(b"");
            let _ignored = WasiStdoutWriter.flush();
            let _ignored = WasiStderrWriter.write(b"");
            let _ignored = WasiStderrWriter.flush();
            let mut z = [];
            let _ignored = WasiStdinReader.read(&mut z);

            let mut vfs = WasiPalVfs;
            core::hint::black_box(
                <WasiPalVfs as coblang_fileio::VirtualFsBackend>::reset_all as fn(&WasiPalVfs),
            )(&vfs);
            let _wb = core::hint::black_box(
                <WasiPalVfs as coblang_fileio::StorageBackend>::default_write_buffering
                    as fn(&WasiPalVfs) -> coblang_fileio::BackendWriteBuffering,
            )(&vfs);
            vfs.mount_file(Path::new(""), b"");
            vfs.mount_file(Path::new("vfs_root_f.bin"), b"012345");
            vfs.mount_file(Path::new("vfs_sub_d/nested.bin"), b"ABCDEF");
            check(vfs.file_exists(Path::new("vfs_root_f.bin")), "vfs_exists");
            check(
                vfs.path_exists(Path::new("vfs_root_f.bin")) == FilePresence::Present,
                "sb_pres",
            );
            check(
                vfs.path_exists(Path::new("vfs_absent.bin")) == FilePresence::Absent,
                "sb_abs",
            );
            check(
                vfs.file_len(Path::new("vfs_root_f.bin")) == Some(6),
                "vfs_len",
            );
            check(
                vfs.read_file(Path::new("vfs_root_f.bin")).is_some(),
                "vfs_read",
            );

            let mut at_buf = [0_u8; 8];
            check(
                vfs.read_at(Path::new("vfs_root_f.bin"), 2, &mut at_buf)
                    .ok()
                    == Some(4),
                "read_at_eof",
            );
            let mut exact2 = [0_u8; 2];
            check(
                vfs.read_at(Path::new("vfs_root_f.bin"), 1, &mut exact2)
                    .ok()
                    == Some(2),
                "read_at_full",
            );
            check(
                vfs.read_at(Path::new("vfs_absent.bin"), 0, &mut exact2)
                    .is_err(),
                "read_at_open_err",
            );
            check(
                vfs.read_at(Path::new("vfs_root_f.bin"), u64::MAX, &mut exact2)
                    .is_err(),
                "read_at_seek_err",
            );

            let mut evt = core::hint::black_box(
                default_wasi_syscall_vtable as fn() -> wasi_pal::WasiSyscallVtable,
            )();
            evt.fd_read = mock_read_eio;
            with_wasi_syscall_vtable(evt, &mut || {
                check(
                    vfs.read_at(Path::new("vfs_root_f.bin"), 0, &mut exact2)
                        .is_err(),
                    "read_at_read_err",
                );
            });

            test_vfs_mutation_and_listing(vfs);
            test_storage_backend_open_streams(&mut vfs);
        }

        /// Exercises `WasiPalVfs` `write_at`, `append_bytes`, `truncate_file`, `rename_file`, and `list_dir`.
        ///
        /// # Arguments
        ///
        /// * `vfs` - `WasiPalVfs` backend instance.
        fn test_vfs_mutation_and_listing(vfs: WasiPalVfs) {
            check(
                vfs.write_at(Path::new("vfs_root_f.bin"), 1, b"XY").is_ok(),
                "write_at_ok",
            );
            check(
                vfs.write_at(Path::new("/no_dir_999/f"), 0, b"X").is_err(),
                "write_at_open_err",
            );
            check(
                vfs.write_at(Path::new("vfs_root_f.bin"), u64::MAX, b"X")
                    .is_err(),
                "write_at_seek_err",
            );
            check(
                vfs.append_bytes(Path::new("vfs_root_f.bin"), b"!").is_ok(),
                "vfs_append",
            );
            check(
                vfs.truncate_file(Path::new("vfs_root_f.bin"), 3).is_ok(),
                "vfs_trunc",
            );
            check(
                vfs.rename_file(Path::new("vfs_root_f.bin"), Path::new("vfs_ren_f.bin"))
                    .is_ok(),
                "vfs_ren",
            );
            check(
                !vfs.list_dir(Path::new("vfs_sub_d")).is_empty(),
                "vfs_list_ok",
            );
            check(
                vfs.list_dir(Path::new("vfs_no_such_dir")).is_empty(),
                "vfs_list_err",
            );
        }

        /// Exercises `WasiPalVfs` `HostFsDelegate::open_host_stream`, `StorageBackend::open_stream`, and cleanup.
        ///
        /// # Arguments
        ///
        /// * `vfs` - Mutable `WasiPalVfs` backend instance.
        fn test_storage_backend_open_streams(vfs: &mut WasiPalVfs) {
            check(
                vfs.open_stream(Path::new("vfs_sub_d"), StorageOpenRequest::ReadOnly)
                    .is_err(),
                "open_stream_isdir",
            );
            check(
                vfs.open_stream(Path::new("vfs_no_file_999"), StorageOpenRequest::ReadOnly)
                    .is_err(),
                "open_stream_missing",
            );
            for req in [
                StorageOpenRequest::CreateTruncateWrite,
                StorageOpenRequest::CreateTruncateReadWrite,
                StorageOpenRequest::ReadWriteCreate,
                StorageOpenRequest::ReadWriteExisting,
                StorageOpenRequest::ReadOnly,
                StorageOpenRequest::AppendExisting,
                StorageOpenRequest::AppendCreate,
            ] {
                if let Ok(mut s) = vfs.open_host_stream(Path::new("vfs_ren_f.bin"), req) {
                    if !matches!(req, StorageOpenRequest::ReadOnly) {
                        let _ignored = s.write_bytes(b"Z");
                    }
                    let mut b1 = [0_u8; 1];
                    let _ignored = s.seek_pos(SeekFrom::Start(0));
                    let _ignored = s.read_bytes(&mut b1);
                    let _ignored = s.flush_bytes();
                }
            }
            check(
                vfs.unlink_file(Path::new("vfs_sub_d/nested.bin")).is_ok(),
                "vfs_unlink",
            );
            let _ignored = wasi_pal::fs_remove_dir(Path::new("vfs_sub_d"));
            check(
                vfs.remove_path(Path::new("vfs_ren_f.bin")).is_ok(),
                "sb_remove",
            );
        }

        /// Exercises freestanding C `errno`, `stdio`, `invoke_main`, `open/read/write/seek/close`, `rename/unlink`, and `getenv`.
        fn test_freestanding_c_stdio_and_fs() {
            check(!wasi_pal::__errno_location().is_null(), "c_errno_loc");
            for idx in [0, 1, 2, 99] {
                let ptr = wasi_pal::coblang_rt_freestanding_stdio_stream(idx);
                check((idx <= 2) != ptr.is_null(), "c_stdio_stream");
            }
            // SAFETY: All pointers and C strings obey C-ABI contracts.
            unsafe {
                check(
                    wasi_pal::coblang_rt_freestanding_invoke_main(None) == 0,
                    "invoke_none",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_invoke_main(Some(dummy_c_main)) == 42,
                    "invoke_real_args",
                );
                let mut vt = default_wasi_syscall_vtable();
                vt.args_sizes_get = mock_no_args;
                with_wasi_syscall_vtable(vt, &mut || {
                    check(
                        wasi_pal::coblang_rt_freestanding_invoke_main(Some(dummy_c_main)) == 42,
                        "invoke_empty_args",
                    );
                });

                check(
                    wasi_pal::coblang_rt_freestanding_open(core::ptr::null(), c"r".as_ptr()) == -1,
                    "c_open_null_path",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_open(c"x".as_ptr(), core::ptr::null()) == -1,
                    "c_open_null_mode",
                );
                for m in [c"w", c"a", c"r+", c"r"] {
                    let fd =
                        wasi_pal::coblang_rt_freestanding_open(c"c_ffi_f.bin".as_ptr(), m.as_ptr());
                    check(fd >= 3, "c_open_modes");
                    if m.to_bytes() == b"w" {
                        check(
                            wasi_pal::coblang_rt_freestanding_write(fd, b"HELLO".as_ptr(), 5) == 5,
                            "c_write_file",
                        );
                    }
                    check(
                        wasi_pal::coblang_rt_freestanding_seek(fd, 0, 0) >= 0,
                        "c_seek_set",
                    );
                    check(
                        wasi_pal::coblang_rt_freestanding_seek(fd, 0, 1) >= 0,
                        "c_seek_cur",
                    );
                    check(
                        wasi_pal::coblang_rt_freestanding_seek(fd, 0, 2) >= 0,
                        "c_seek_end",
                    );
                    check(
                        wasi_pal::coblang_rt_freestanding_seek(fd, -1, 0) == -1,
                        "c_seek_neg",
                    );
                    check(
                        wasi_pal::coblang_rt_freestanding_seek(fd, 0, 99) == -1,
                        "c_seek_bad_w",
                    );
                    let mut rb = [0_u8; 2];
                    let _ignored = wasi_pal::coblang_rt_freestanding_seek(fd, 0, 0);
                    let _ignored = wasi_pal::coblang_rt_freestanding_read(fd, rb.as_mut_ptr(), 2);
                    let _ignored = wasi_pal::coblang_rt_freestanding_close(fd);
                }
                check(
                    wasi_pal::coblang_rt_freestanding_open(
                        c"c_no_file_999".as_ptr(),
                        c"r".as_ptr(),
                    ) == -1,
                    "c_open_missing",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_seek(9999, 0, 1) == -1,
                    "c_seek_bad_fd",
                );
            }
            test_freestanding_c_rw_and_env();
        }

        /// Exercises freestanding C `read`/`write` edge cases, `rename`, `unlink`, and `getenv`.
        fn test_freestanding_c_rw_and_env() {
            // SAFETY: All pointers and C strings obey C-ABI contracts.
            unsafe {
                check(
                    wasi_pal::coblang_rt_freestanding_read(0, core::ptr::null_mut(), 0) == 0,
                    "c_read_zero",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_read(0, core::ptr::null_mut(), 4) == -1,
                    "c_read_null",
                );
                let mut b1 = [0_u8; 1];
                check(
                    wasi_pal::coblang_rt_freestanding_read(9999, b1.as_mut_ptr(), 1) == -1,
                    "c_read_bad_fd",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_write(1, core::ptr::null(), 0) == 0,
                    "c_write_zero",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_write(1, core::ptr::null(), 4) == -1,
                    "c_write_null",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_write(9999, b"X".as_ptr(), 1) == -1,
                    "c_write_bad_fd",
                );

                super::set_virtual_stdio_enabled(true);
                super::feed_virtual_stdin_bytes(b"Q");
                check(
                    wasi_pal::coblang_rt_freestanding_read(0, b1.as_mut_ptr(), 1) == 1,
                    "c_read_virt",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_write(1, b"A".as_ptr(), 1) == 1,
                    "c_write_virt_1",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_write(2, b"B".as_ptr(), 1) == 1,
                    "c_write_virt_2",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_write(9999, b"C".as_ptr(), 1) == -1,
                    "c_write_virt_other",
                );
                super::set_virtual_stdio_enabled(false);
                let mut r0_vt = default_wasi_syscall_vtable();
                r0_vt.fd_read = mock_read_eio;
                with_wasi_syscall_vtable(r0_vt, &mut || {
                    check(
                        wasi_pal::coblang_rt_freestanding_read(0, b1.as_mut_ptr(), 1) == -1,
                        "c_read_0_host_err",
                    );
                });
            }
            test_freestanding_c_rename_unlink_getenv();
        }

        /// Exercises freestanding C `rename`, `unlink`, and `getenv` entrypoints.
        fn test_freestanding_c_rename_unlink_getenv() {
            // SAFETY: All pointers and C strings obey C-ABI contracts.
            unsafe {
                check(
                    wasi_pal::coblang_rt_freestanding_rename(core::ptr::null(), c"b".as_ptr())
                        == -1,
                    "c_ren_null1",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_rename(c"a".as_ptr(), core::ptr::null())
                        == -1,
                    "c_ren_null2",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_rename(
                        c"c_ffi_f.bin".as_ptr(),
                        c"c_ffi_f2.bin".as_ptr(),
                    ) == 0,
                    "c_ren_ok",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_rename(
                        c"c_no_src_999".as_ptr(),
                        c"c_dst".as_ptr(),
                    ) == -1,
                    "c_ren_err",
                );

                check(
                    wasi_pal::coblang_rt_freestanding_unlink(core::ptr::null()) == -1,
                    "c_unlink_null",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_unlink(c"c_ffi_f2.bin".as_ptr()) == 0,
                    "c_unlink_ok",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_unlink(c"c_ffi_f2.bin".as_ptr()) == -1,
                    "c_unlink_err",
                );

                check(
                    wasi_pal::coblang_rt_freestanding_getenv(core::ptr::null()).is_null(),
                    "c_getenv_null",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_getenv(c"NO_SUCH_C_ENV_999".as_ptr())
                        .is_null(),
                    "c_getenv_miss",
                );
                wasi_pal::set_env("C_GETENV_KEY", "hello_c");
                let p1 = wasi_pal::coblang_rt_freestanding_getenv(c"C_GETENV_KEY".as_ptr());
                let p2 = wasi_pal::coblang_rt_freestanding_getenv(c"C_GETENV_KEY".as_ptr());
                check(!p1.is_null() && p1 == p2, "c_getenv_cached");
            }
        }

        /// Exercises `coblang_rt_freestanding_c_{malloc,calloc,realloc,free}` across valid, zero, overflow, layout, and OOM paths.
        fn test_freestanding_c_heap() {
            let too_big_for_max_mem: usize = 256 * 1024 * 1024;
            let layout_overflow: usize = isize::MAX as usize;
            // SAFETY: Pointers passed to `realloc`/`free` were allocated by `coblang_rt_freestanding_c_*`.
            unsafe {
                wasi_pal::coblang_rt_freestanding_c_free(core::ptr::null_mut());

                check(
                    wasi_pal::coblang_rt_freestanding_c_malloc(usize::MAX).is_null(),
                    "malloc_add_ovf",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_c_malloc(layout_overflow).is_null(),
                    "malloc_layout_err",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_c_malloc(too_big_for_max_mem).is_null(),
                    "malloc_oom_null",
                );

                check(
                    wasi_pal::coblang_rt_freestanding_c_calloc(usize::MAX, 2).is_null(),
                    "calloc_mul_ovf",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_c_calloc(1, usize::MAX).is_null(),
                    "calloc_add_ovf",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_c_calloc(1, layout_overflow).is_null(),
                    "calloc_layout_err",
                );
                check(
                    wasi_pal::coblang_rt_freestanding_c_calloc(1, too_big_for_max_mem).is_null(),
                    "calloc_oom_null",
                );

                let m0 = wasi_pal::coblang_rt_freestanding_c_malloc(0);
                check(!m0.is_null(), "malloc_0");
                let r_ovf = wasi_pal::coblang_rt_freestanding_c_realloc(m0, usize::MAX);
                check(r_ovf.is_null(), "realloc_add_ovf");
                let r_oom = wasi_pal::coblang_rt_freestanding_c_realloc(m0, too_big_for_max_mem);
                check(r_oom.is_null(), "realloc_oom_null");
                let r_grow = wasi_pal::coblang_rt_freestanding_c_realloc(m0, 64);
                check(!r_grow.is_null(), "realloc_grow");
                let r_free = wasi_pal::coblang_rt_freestanding_c_realloc(r_grow, 0);
                check(r_free.is_null(), "realloc_zero_frees");

                let c_blk = wasi_pal::coblang_rt_freestanding_c_calloc(4, 8);
                check(!c_blk.is_null(), "calloc_ok");
                wasi_pal::coblang_rt_freestanding_c_free(c_blk);

                let r_from_null =
                    wasi_pal::coblang_rt_freestanding_c_realloc(core::ptr::null_mut(), 32);
                check(!r_from_null.is_null(), "realloc_null");
                wasi_pal::coblang_rt_freestanding_c_free(r_from_null);
            }
        }
    }

    /// Exercises `rt_pal` and `wasi_pal` `MemoryVfs` fallback paths when no host directory is preopened.
    fn run_no_preopen_suite() {
        #[cfg(not(target_os = "unknown"))]
        {
            set_force_memory_vfs_mode(true);
            set_virtual_stdio_enabled(true);
        }
        rt_pal::ensure_wasi_pal_initialized();
        let _def_state = coblang_rt::CAbiRuntimeState::default();
        check(!rt_pal::has_host_filesystem(), "no_preopen_no_host_fs");

        #[cfg(target_os = "unknown")]
        {
            let ap = Path::new("any");
            check(
                !coblang_rt::wasi_pal::has_preopened_host_dir(),
                "no_preopen_dot_fd",
            );
            check(
                coblang_rt::wasi_pal::set_current_dir(Path::new("/virtual_dir")).is_ok(),
                "no_preopen_chdir",
            );
            check(coblang_rt::wasi_pal::fs_stat(ap).is_err(), "np_stat");
            check(
                coblang_rt::wasi_pal::wasi_open_path(ap, 0, 0).is_err(),
                "np_open",
            );
            check(coblang_rt::wasi_pal::fs_create_dir(ap).is_err(), "np_mkdir");
            check(
                coblang_rt::wasi_pal::fs_create_dir_all(ap).is_err(),
                "np_mkdir_all",
            );
            check(coblang_rt::wasi_pal::fs_remove_file(ap).is_err(), "np_rm");
            check(coblang_rt::wasi_pal::fs_remove_dir(ap).is_err(), "np_rmdir");
            check(coblang_rt::wasi_pal::fs_rename(ap, ap).is_err(), "np_ren");
            check(coblang_rt::wasi_pal::fs_read_dir(ap).is_err(), "np_readdir");
        }

        let vp = Path::new("vfs_only.dat");
        check(rt_pal::rt_fs_write(vp, b"1234").is_ok(), "vfs_write");
        check(rt_pal::rt_fs_append(vp, b"56").is_ok(), "vfs_append");
        check(
            rt_pal::rt_fs_exists(vp) && rt_pal::rt_fs_is_file(vp),
            "vfs_exists",
        );
        check(rt_pal::rt_fs_is_dir(Path::new(".")), "vfs_dot_dir");
        check(
            !rt_pal::rt_fs_is_dir(Path::new("other_dir")),
            "vfs_other_dir",
        );
        check(rt_pal::rt_fs_file_len(vp) == Some(6), "vfs_file_len");
        check(rt_pal::rt_fs_read(vp).is_ok(), "vfs_read");
        check(
            rt_pal::rt_fs_read(Path::new("vfs_miss")).is_err(),
            "vfs_read_miss",
        );
        check(rt_pal::rt_fs_set_len(vp, 3).is_ok(), "vfs_set_len");
        let vp2 = Path::new("vfs_ren.dat");
        let vp3 = Path::new("vfs_cp.dat");
        check(rt_pal::rt_fs_rename(vp, vp2).is_ok(), "vfs_rename");
        check(
            rt_pal::rt_fs_rename(Path::new("vfs_miss"), vp2).is_err(),
            "vfs_rename_err",
        );
        check(rt_pal::rt_fs_copy(vp2, vp3).ok() == Some(3), "vfs_copy");
        check(
            rt_pal::rt_fs_copy(Path::new("vfs_miss"), vp3).is_err(),
            "vfs_copy_err",
        );
        check(
            rt_pal::rt_fs_set_len(Path::new("vfs_new_trunc"), 4).is_ok(),
            "vfs_set_len_new",
        );
        let _ignored = rt_pal::rt_fs_remove_file(Path::new("vfs_new_trunc"));
        check(
            rt_pal::rt_fs_append(Path::new("vfs_ren.dat/child"), b"x").is_err(),
            "vfs_append_err",
        );
        check(
            rt_pal::rt_fs_set_len(Path::new("vfs_ren.dat/child"), 4).is_err(),
            "vfs_set_len_err",
        );
        check(
            rt_pal::rt_fs_remove_file(Path::new("vfs_miss")).is_err(),
            "vfs_rm_err",
        );
        check(
            rt_pal::rt_fs_create_dir(Path::new("vd")).is_ok(),
            "vfs_mkdir",
        );
        check(
            rt_pal::rt_fs_create_dir_all(Path::new("vd/s")).is_ok(),
            "vfs_mkdir_all",
        );
        check(
            rt_pal::rt_fs_remove_dir(Path::new("vd/s")).is_ok(),
            "vfs_rmdir",
        );
        let _list = rt_pal::rt_fs_read_dir(Path::new("."));

        run_no_preopen_builtins_and_isam();

        let _ignored = rt_pal::rt_fs_remove_file(vp2);
        let _ignored = rt_pal::rt_fs_remove_file(vp3);
    }

    /// Exercises `cob_builtins_abi`, `posix_stat`, `fileio_abi`, and `screen_abi` without host preopens.
    fn run_no_preopen_builtins_and_isam() {
        // SAFETY: All pointers reference valid stack buffers.
        unsafe {
            #[cfg(target_os = "unknown")]
            {
                let mut det = [0_u8; 24];
                let mut inf = [0_u8; 16];
                check(
                    CBL_CHECK_FILE_EXIST(c"vfs_ren.dat".as_ptr().cast(), det.as_mut_ptr()) == 0,
                    "vfs_cbl_exist_ok",
                );
                check(
                    CBL_CHECK_FILE_EXIST(c"vfs_miss.dat".as_ptr().cast(), det.as_mut_ptr()) == 35,
                    "vfs_cbl_exist_miss",
                );
                check(
                    C_FILEINFO(c"vfs_ren.dat".as_ptr().cast(), inf.as_mut_ptr()) == 0,
                    "vfs_c_fileinfo_ok",
                );
                check(
                    C_FILEINFO(c"vfs_miss.dat".as_ptr().cast(), inf.as_mut_ptr()) == 1,
                    "vfs_c_fileinfo_miss",
                );
            }
            let _ignored = C_SLEEP(b"0000".as_ptr());

            let mut st_buf = CobPosixStatBuf::default();
            check(
                posix_stat(
                    c"vfs_ren.dat".as_ptr(),
                    &raw mut st_buf,
                    size_of::<CobPosixStatBuf>(),
                ) == 0,
                "vfs_posix_stat",
            );

            let mut fstat = *b"00";
            let isam_raw = encode_file_connector_spec(&make_wire_spec(
                80,
                HirFileOrganization::Indexed,
                WireAssignKind::Literal(String::from("vfs_isam.dat")),
                HirFileLockMode::Automatic,
                None,
            ));
            open_wire(&isam_raw, 1, 0, &mut fstat);
            write_wire(&isam_raw, b"K001DATA", &mut fstat);
            close_wire(&isam_raw, &mut fstat);
            open_wire(&isam_raw, 2, 0, &mut fstat);
            let mut rbuf = [b' '; 8];
            read_wire(&isam_raw, &mut rbuf, 1, Some(&mut fstat));
            close_wire(&isam_raw, &mut fstat);
        }

        #[cfg(target_os = "unknown")]
        {
            set_virtual_stdio_enabled(false);
            feed_virtual_stdin_bytes(b"V");
            let mut la = VecDeque::new();
            check(
                poll_stdin_byte(0, &mut la, 0).is_some(),
                "no_preopen_poll_some",
            );
            check(
                poll_stdin_byte(0, &mut la, 0).is_none(),
                "no_preopen_poll_none",
            );
            set_virtual_stdio_enabled(true);
        }
    }

    /// Runs the main preopened-sandbox WebAssembly coverage suite across all 5 crates.
    fn run_main_suite() {
        set_wasm_guest_pid_override(TEST_RPC_PID);
        set_wasm_host_spin_limits(0, 2);

        test_common_sort_storage_dynload();
        test_lib_and_rt_pal_preopen();
        test_accept_and_display_printer();
        test_m11_m13_cobol2023_screen();
        test_builtins_and_x91();
        test_posix_and_wasi_c_compat();
        test_fileio_wasm_pipes_and_locks();
        test_lifecycle_wasm_paths();
        #[cfg(target_os = "unknown")]
        wasi_pal_tests::run_all_wasi_pal_tests();

        cob_tidy();
    }

    /// Repairs `wasi-sdk` single-threaded `wasm32-wasip2` `__wasilibc_pthread_self.next` circular list link
    /// before Rust `std` `LazyKey::lazy_init` invokes `pthread_key_delete(0)`.
    #[cfg(all(target_os = "wasi", target_env = "p2", not(target_feature = "atomics")))]
    fn init_wasip2_main_pthread_circular_list() {
        unsafe extern "C" {
            /// `wasi-libc` static main-thread `struct __pthread` descriptor (`108` bytes).
            static mut __wasilibc_pthread_self: [usize; 27];
        }
        // SAFETY: Invoked once at single-threaded `_start` entry before any `thread_local!` access;
        // sets `self` (`[0]`) and `next` (`[2]`, byte offset `8`) to `&__wasilibc_pthread_self`.
        unsafe {
            let head = (&raw mut __wasilibc_pthread_self).addr();
            let ptr = (&raw mut __wasilibc_pthread_self).cast::<usize>();
            if *ptr.add(2) == 0 {
                *ptr = head;
                *ptr.add(2) = head;
            }
        }
    }

    /// Dispatches the requested guest test mode (`COBLANG_COV_MODE`) and persists `.profraw` counters.
    pub fn run_entry() {
        #[cfg(all(target_os = "wasi", target_env = "p2", not(target_feature = "atomics")))]
        init_wasip2_main_pthread_circular_list();

        let mode = rt_pal::rt_env_var("COBLANG_COV_MODE").unwrap_or_else(|| String::from("main"));
        match mode.as_str() {
            "no-preopen" => {
                run_no_preopen_suite();
                flush_guest_profraw();
            }
            "exit-sigterm" => {
                register_wasm_pre_exit_flush_hook(Some(flush_guest_profraw));
                unset_guest_env("COB_SIGNAL_REGIME");
                handle_sigterm_request_in_continue_after();
            }
            "exit-sighandler" => {
                register_wasm_pre_exit_flush_hook(Some(flush_guest_profraw));
                with_c_abi_state(|st| {
                    st.stop_run_exit_enabled = true;
                    st.reset();
                });
                cob_sig_handler(11);
            }
            #[cfg(target_os = "unknown")]
            "exit-freestanding" => {
                register_wasm_pre_exit_flush_hook(Some(flush_guest_profraw));
                coblang_rt::wasi_pal::coblang_rt_freestanding_exit(0);
            }
            _ => {
                run_main_suite();
                flush_guest_profraw();
            }
        }
        if FAILED_CHECKS.load(Ordering::SeqCst) != 0 {
            #[cfg(target_os = "unknown")]
            coblang_rt::wasi_pal::exit_guest(99);
            #[cfg(not(target_os = "unknown"))]
            std::process::exit(99);
        }
    }
}

/// Entrypoint for the WebAssembly guest runtime coverage runner example.
fn main() {
    #[cfg(not(target_family = "wasm"))]
    {
        for profile in [
            coblang_common::WasmFeatureProfile::Mvp,
            coblang_common::WasmFeatureProfile::ModernBaseline,
            coblang_common::WasmFeatureProfile::HighPerfSimdTailCall,
            coblang_common::WasmFeatureProfile::ThreadsSharedMem,
            coblang_common::WasmFeatureProfile::Memory64Simd,
        ] {
            let _fs = coblang_common::WasmFeatureSet::from_profile(profile);
        }
    }
    #[cfg(target_family = "wasm")]
    wasm_suite::run_entry();
}

/// Exercises `main()` during native `cargo llvm-cov --all-targets` runs.
#[cfg(not(target_family = "wasm"))]
#[test]
fn native_example_smoke() {
    main();
}
