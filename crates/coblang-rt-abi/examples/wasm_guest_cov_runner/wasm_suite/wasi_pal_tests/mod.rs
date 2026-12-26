//! Freestanding `wasi_pal.rs` mock syscall vtable and path/fd unit tests.

/// Freestanding VFS, C stdio, and heap test cases.
mod vfs_mock_cases;
use self::vfs_mock_cases::*;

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
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as usize as *mut u8, cap as usize) };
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
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as usize as *mut u8, cap as usize) };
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
    let dst =
        unsafe { core::slice::from_raw_parts_mut(buf_p as usize as *mut u8, buf_len as usize) };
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
unsafe extern "C" fn mock_short_write(_fd: i32, _iovs: u32, _len: u32, nwritten_p: u32) -> i32 {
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
unsafe extern "C" fn mock_read_then_err(_fd: i32, _iovs: u32, _len: u32, nread_p: u32) -> i32 {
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
const unsafe extern "C" fn dummy_c_main(arg_count: c_int, arg_ptrs: *mut *mut c_char) -> c_int {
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
