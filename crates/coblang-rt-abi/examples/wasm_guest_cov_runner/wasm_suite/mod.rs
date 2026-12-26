//! Guest `.profraw` serializer and WebAssembly runtime unit-test suite.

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
    start_exception_check_stderr_tee_with, try_read_wasi_redirected_stdin_line, with_c_abi_state,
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
unsafe extern "C" fn mock_poll_timeout(_in_p: u32, _out_p: u32, _nsubs: u32, nev_p: u32) -> i32 {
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
    let dest =
        rt_pal::rt_env_var("COBLANG_PROFRAW_OUT").unwrap_or_else(|| String::from("guest.profraw"));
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

/// File I/O pipe, ISAM lock, and lifecycle signal guest cases.
mod fileio_pipe_cases;
use self::fileio_pipe_cases::*;
/// Preopen PAL, console/screen, builtins, and POSIX/WASI C compatibility cases.
mod pal_preopen_cases;
use self::pal_preopen_cases::*;
/// Comprehensive unit-test suite for `wasi_pal.rs` (`wasm*-unknown-unknown`).
#[cfg(target_os = "unknown")]
mod wasi_pal_tests;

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
