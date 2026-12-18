//! Unit and integration tests for WebAssembly host staging C-ABI hooks (`coblang_rt_vfs_*`,
//! `coblang_rt_wasm_*`), [`VirtualPosixFdTable`], 32-bit/64-bit pointer slot decoding,
//! and WASM linear-memory readability bounds.

#![deny(clippy::indexing_slicing)]

use std::ffi::CString;
use std::io::{BufRead, Read, Write};
use std::ptr;
use std::sync::{Mutex, MutexGuard};

use coblang_common::Result;
use coblang_decimal::{OverpunchDialect, PackedSignPolicy};
use coblang_hir::{HirDisplayStyle, HirType, JustifiedSpec};
use coblang_pic::MoveFieldDesc;
use coblang_rt::{
    SYSTEM, VirtualStderrWriter, VirtualStdinReader, VirtualStdoutWriter, coblang_rt_accept,
    coblang_rt_display, coblang_rt_vfs_mount_file, coblang_rt_vfs_read_file, coblang_rt_vfs_reset,
    coblang_rt_vfs_unlink, coblang_rt_wasm_feed_stdin, coblang_rt_wasm_screen_snapshot_utf8,
    coblang_rt_wasm_set_unix_clock, coblang_rt_wasm_take_stderr, coblang_rt_wasm_take_stdout,
    invoke_wasm_system_command, is_memory_vfs_mode_active, is_virtual_stdio_enabled,
    pop_virtual_stdin_byte, register_wasm_system_command_hook, reset_virtual_stdio_buffers,
    set_force_memory_vfs_mode, set_virtual_stdio_enabled,
};
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};

/// Serializes tests in this binary that mutate process-wide `global_memory_vfs` and virtual stdio buffers.
static WASM_HOST_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`WASM_HOST_TEST_LOCK`], recovering cleanly if poisoned.
fn lock_wasm_host_test() -> MutexGuard<'static, ()> {
    WASM_HOST_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Deterministic `SYSTEM` command callback used by [`wasm_pointer_helpers_system_hook_and_clock_preinit`].
///
/// # Arguments
///
/// * `cmd` - UTF-8 shell command string passed by `SYSTEM`.
fn mock_system_hook(cmd: &str) -> i32 {
    if cmd == "echo wasm" { 42 } else { 7 }
}

/// Exercises `coblang_rt_vfs_mount_file` and `coblang_rt_vfs_read_file` null/empty error guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `coblang_rt_vfs_*` guard paths directly."
)]
fn wasm_vfs_c_abi_guard_checks() {
    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    let path = b"datasets/input.dat";
    let payload = b"WASM-PAYLOAD-123";

    // SAFETY: Tests null-path guard with `path_ptr == null`.
    let rc_null_path = unsafe { coblang_rt_vfs_mount_file(ptr::null(), 4, payload.as_ptr(), 4) };
    assert_eq!(rc_null_path, -1);

    // SAFETY: `path` and `payload` point to valid byte slices; `path_len == 0` tests empty guard.
    let rc_zero_len = unsafe { coblang_rt_vfs_mount_file(path.as_ptr(), 0, payload.as_ptr(), 4) };
    assert_eq!(rc_zero_len, -1);

    // SAFETY: `b"   "` and `payload` are valid slices; tests whitespace-only path rejection.
    let rc_blank = unsafe { coblang_rt_vfs_mount_file(b"   ".as_ptr(), 3, payload.as_ptr(), 4) };
    assert_eq!(rc_blank, -1);

    // SAFETY: Tests null `data_ptr` guard when `data_len > 0`.
    let rc_null_data =
        unsafe { coblang_rt_vfs_mount_file(path.as_ptr(), path.len() as u64, ptr::null(), 5) };
    assert_eq!(rc_null_data, -1);

    // SAFETY: Tests oversized `data_len > 0x7FFF_FFFF` guard.
    let rc_huge_data = unsafe {
        coblang_rt_vfs_mount_file(path.as_ptr(), path.len() as u64, payload.as_ptr(), u64::MAX)
    };
    assert_eq!(rc_huge_data, -1);

    // SAFETY: `b"empty.dat"` is 9 bytes and `data_len == 0` permits null `data_ptr`.
    let rc_empty = unsafe { coblang_rt_vfs_mount_file(b"empty.dat".as_ptr(), 9, ptr::null(), 0) };
    assert_eq!(rc_empty, 0);

    let mut out_len = 99_u64;
    // SAFETY: Null `path_ptr` with valid `out_len` exercises invalid-path guard in `coblang_rt_vfs_read_file`.
    let rc_read_bad_path =
        unsafe { coblang_rt_vfs_read_file(ptr::null(), 0, ptr::null_mut(), 0, &raw mut out_len) };
    assert_eq!(rc_read_bad_path, -1);
    // SAFETY: `b"empty.dat"` is 9 bytes and `&raw mut out_len` is valid; zero-byte file needs no `dst_ptr` write.
    let rc_read_empty = unsafe {
        coblang_rt_vfs_read_file(
            b"empty.dat".as_ptr(),
            9,
            ptr::null_mut(),
            1,
            &raw mut out_len,
        )
    };
    assert_eq!(rc_read_empty, 0);
    assert_eq!(out_len, 0);
    coblang_rt_vfs_reset();
}

/// Exercises `coblang_rt_vfs_*` payload staging, size probing, capacity errors, and unlink.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `coblang_rt_vfs_*` staging lifecycle directly."
)]
fn wasm_vfs_c_abi_staging_and_unlink() {
    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    let path = b"datasets/input.dat";
    let payload = b"WASM-PAYLOAD-123";
    let mut out_len = 0_u64;

    // SAFETY: Both `path` and `payload` point to valid byte arrays of the specified lengths.
    let rc_mount = unsafe {
        coblang_rt_vfs_mount_file(
            path.as_ptr(),
            path.len() as u64,
            payload.as_ptr(),
            payload.len() as u64,
        )
    };
    assert_eq!(rc_mount, 0);

    // SAFETY: Tests null `out_len` rejection with valid `path`.
    let rc_null_out = unsafe {
        coblang_rt_vfs_read_file(
            path.as_ptr(),
            path.len() as u64,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        )
    };
    assert_eq!(rc_null_out, -1);

    // SAFETY: Size probe (`dst_ptr == null`, `dst_cap == 0`) writes only to valid `out_len`.
    let rc_probe = unsafe {
        coblang_rt_vfs_read_file(
            path.as_ptr(),
            path.len() as u64,
            ptr::null_mut(),
            0,
            &raw mut out_len,
        )
    };
    assert_eq!(rc_probe, 0);
    assert_eq!(out_len, payload.len() as u64);

    let mut small = [0_u8; 4];
    // SAFETY: `small` has capacity 4; returns `-2` because payload is 16 bytes.
    let rc_small = unsafe {
        coblang_rt_vfs_read_file(
            path.as_ptr(),
            path.len() as u64,
            small.as_mut_ptr(),
            small.len() as u64,
            &raw mut out_len,
        )
    };
    assert_eq!(rc_small, -2);

    // SAFETY: Tests null `dst_ptr` rejection when `dst_cap >= file_len > 0`.
    let rc_null_dst = unsafe {
        coblang_rt_vfs_read_file(
            path.as_ptr(),
            path.len() as u64,
            ptr::null_mut(),
            32,
            &raw mut out_len,
        )
    };
    assert_eq!(rc_null_dst, -1);

    let mut full = vec![0_u8; payload.len()];
    // SAFETY: `full` is a mutable buffer of `payload.len()` bytes and `out_len` is valid.
    let rc_full = unsafe {
        coblang_rt_vfs_read_file(
            path.as_ptr(),
            path.len() as u64,
            full.as_mut_ptr(),
            full.len() as u64,
            &raw mut out_len,
        )
    };
    assert_eq!(rc_full, 0);
    assert_eq!(full, payload);

    // SAFETY: Tests null path guard on `coblang_rt_vfs_unlink`.
    let rc_unlink_null = unsafe { coblang_rt_vfs_unlink(ptr::null(), 0) };
    assert_eq!(rc_unlink_null, -1);
    // SAFETY: `path` is a valid slice of `path.len()` bytes.
    let rc_unlink_ok = unsafe { coblang_rt_vfs_unlink(path.as_ptr(), path.len() as u64) };
    assert_eq!(rc_unlink_ok, 0);
    // SAFETY: Second unlink on already-deleted file returns `-1`.
    let rc_unlink_again = unsafe { coblang_rt_vfs_unlink(path.as_ptr(), path.len() as u64) };
    assert_eq!(rc_unlink_again, -1);
    // SAFETY: Reading deleted file returns `-1` without writing to `full`.
    let rc_after_unlink = unsafe {
        coblang_rt_vfs_read_file(
            path.as_ptr(),
            path.len() as u64,
            full.as_mut_ptr(),
            full.len() as u64,
            &raw mut out_len,
        )
    };
    assert_eq!(rc_after_unlink, -1);
    coblang_rt_vfs_reset();
}

/// Exercises virtual `stdin`/`stdout`/`stderr` ring buffers and `DISPLAY`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `coblang_rt_wasm_*` virtual stdio and `coblang_rt_display` exports."
)]
fn wasm_virtual_stdio_and_display_buffers() {
    let _guard = lock_wasm_host_test();
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    assert!(is_virtual_stdio_enabled());

    // SAFETY: Zero-length stdin feed permits null pointer.
    let rc_feed_empty = unsafe { coblang_rt_wasm_feed_stdin(ptr::null(), 0) };
    assert_eq!(rc_feed_empty, 0);
    // SAFETY: Non-zero length with null pointer is rejected cleanly with `-1`.
    let rc_feed_null = unsafe { coblang_rt_wasm_feed_stdin(ptr::null(), 4) };
    assert_eq!(rc_feed_null, -1);
    // SAFETY: Oversized `src_len > 0x7FFF_FFFF` is rejected before dereferencing `src_ptr`.
    let rc_feed_huge = unsafe { coblang_rt_wasm_feed_stdin(b"X".as_ptr(), u64::MAX) };
    assert_eq!(rc_feed_huge, -1);
    let input = b"HELLO-FROM-JS\nREST";
    // SAFETY: `input` points to `input.len()` valid bytes.
    let rc_feed_ok = unsafe { coblang_rt_wasm_feed_stdin(input.as_ptr(), input.len() as u64) };
    assert_eq!(rc_feed_ok, 0);

    {
        let mut rdr = VirtualStdinReader::default();
        let mut line = String::new();
        assert!(rdr.read_line(&mut line).is_ok());
        assert_eq!(line, "HELLO-FROM-JS\n");
    }
    assert_eq!(pop_virtual_stdin_byte(), Some(b'R'));
    {
        let mut rdr2 = VirtualStdinReader::default();
        let mut first = [0_u8; 1];
        let mut rest = [0_u8; 2];
        assert_eq!(rdr2.read(&mut first).unwrap_or(0), 1);
        assert_eq!(rdr2.read(&mut rest).unwrap_or(0), 2);
        assert_eq!(&first, b"E");
        assert_eq!(&rest, b"ST");
    }
    assert!(VirtualStdoutWriter.flush().is_ok());
    assert!(VirtualStderrWriter.flush().is_ok());

    let msg = b"HI";
    let ptrs = [msg.as_ptr()];
    let lens = [msg.len()];
    let kinds = [0_u8];
    let scales = [0_i16];
    // SAFETY: Parallel 1-element arrays `ptrs`, `lens`, `kinds`, and `scales` are valid for `count = 1`.
    let rc_disp = unsafe {
        coblang_rt_display(
            0,
            1,
            ptrs.as_ptr(),
            lens.as_ptr(),
            kinds.as_ptr(),
            scales.as_ptr(),
            1,
        )
    };
    assert_eq!(rc_disp, 0);
    let _ignored = VirtualStderrWriter.write_all(b"ERR!");

    let mut out_len = 0_u64;
    // SAFETY: Tests null `out_len` guard.
    let rc_take_null_out =
        unsafe { coblang_rt_wasm_take_stdout(ptr::null_mut(), 0, ptr::null_mut()) };
    assert_eq!(rc_take_null_out, -1);
    // SAFETY: Tests null `dst_ptr` guard when `dst_cap > 0`.
    let rc_take_null_dst =
        unsafe { coblang_rt_wasm_take_stdout(ptr::null_mut(), 8, &raw mut out_len) };
    assert_eq!(rc_take_null_dst, -1);
    // SAFETY: Probe mode (`dst_ptr == null`, `dst_cap == 0`) writes pending length into `out_len`.
    let rc_take_probe =
        unsafe { coblang_rt_wasm_take_stdout(ptr::null_mut(), 0, &raw mut out_len) };
    assert_eq!(rc_take_probe, 0);
    assert_eq!(out_len, 3);
    let mut non_null_zero = [0_u8; 1];
    // SAFETY: `non_null_zero` is non-null with `dst_cap == 0`, testing 0-byte drain.
    let rc_take_zero =
        unsafe { coblang_rt_wasm_take_stdout(non_null_zero.as_mut_ptr(), 0, &raw mut out_len) };
    assert_eq!(rc_take_zero, 0);
    assert_eq!(out_len, 0);

    let mut out_buf = [0_u8; 8];
    // SAFETY: `out_buf` has 8 writable bytes and `out_len` is valid.
    let rc_take_out =
        unsafe { coblang_rt_wasm_take_stdout(out_buf.as_mut_ptr(), 8, &raw mut out_len) };
    assert_eq!(rc_take_out, 0);
    assert_eq!(out_buf.get(..3), Some(&b"HI\n"[..]));

    // SAFETY: `out_buf` has 8 writable bytes and `out_len` is valid.
    let rc_take_err =
        unsafe { coblang_rt_wasm_take_stderr(out_buf.as_mut_ptr(), 8, &raw mut out_len) };
    assert_eq!(rc_take_err, 0);
    assert_eq!(out_buf.get(..4), Some(&b"ERR!"[..]));

    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();
}

/// Exercises virtual `ACCEPT` and `coblang_rt_wasm_screen_snapshot_utf8` exports.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `coblang_rt_accept` and `coblang_rt_wasm_screen_snapshot_utf8` exports."
)]
fn wasm_virtual_accept_and_screen_snapshot() {
    let _guard = lock_wasm_host_test();
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);

    let line2 = b"ABCD\n";
    // SAFETY: `line2` is a valid 5-byte slice.
    let _ignored = unsafe { coblang_rt_wasm_feed_stdin(line2.as_ptr(), line2.len() as u64) };
    let spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty: HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
            decimal_char: b'.',
            currency_symbol: '$',
            overpunch: OverpunchDialect::AsciiGnu,
            display_style: HirDisplayStyle::IsoPicWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut dst = [b' '; 4];
    // SAFETY: `dst` (4 bytes) and `spec` (`spec.len()` bytes) are valid buffers.
    let rc_acc = unsafe { coblang_rt_accept(0, 0, dst.as_mut_ptr(), 4, spec.as_ptr(), spec.len()) };
    assert_eq!(rc_acc, 0);
    assert_eq!(&dst, b"ABCD");
    // SAFETY: Omitted destination (`is_omitted == 1`) does not dereference `dst_ptr` or `spec_ptr`.
    let rc_omit = unsafe { coblang_rt_accept(2, 1, ptr::null_mut(), 0, ptr::null(), 0) };
    assert_eq!(rc_omit, 0);

    let mut out_buf = [0_u8; 8];
    let mut snap_len = 0_u64;
    // SAFETY: Tests null `out_len` guard on screen snapshot.
    let rc_snap_null =
        unsafe { coblang_rt_wasm_screen_snapshot_utf8(ptr::null_mut(), 0, ptr::null_mut()) };
    assert_eq!(rc_snap_null, -1);
    // SAFETY: Size probe (`dst_ptr == null`, `dst_cap == 0`) writes required byte count to `snap_len`.
    let rc_snap_probe =
        unsafe { coblang_rt_wasm_screen_snapshot_utf8(ptr::null_mut(), 0, &raw mut snap_len) };
    assert_eq!(rc_snap_probe, 0);
    assert!(snap_len >= 24 * 80);
    // SAFETY: `out_buf` is 4 bytes, testing `-2` insufficient-capacity response.
    let rc_snap_small =
        unsafe { coblang_rt_wasm_screen_snapshot_utf8(out_buf.as_mut_ptr(), 4, &raw mut snap_len) };
    assert_eq!(rc_snap_small, -2);
    // SAFETY: Null `dst_ptr` with non-zero `dst_cap` returns `-1`.
    let rc_snap_null_dst = unsafe {
        coblang_rt_wasm_screen_snapshot_utf8(ptr::null_mut(), snap_len, &raw mut snap_len)
    };
    assert_eq!(rc_snap_null_dst, -1);
    let mut snap_buf = vec![0_u8; usize::try_from(snap_len).unwrap_or(0)];
    // SAFETY: `snap_buf` has `snap_buf.len()` writable bytes and `snap_len` is valid.
    let rc_snap_ok = unsafe {
        coblang_rt_wasm_screen_snapshot_utf8(
            snap_buf.as_mut_ptr(),
            snap_buf.len() as u64,
            &raw mut snap_len,
        )
    };
    assert_eq!(rc_snap_ok, 0);

    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();
}

/// Exercises pointer-slot decoding, WASM linear-memory range checks, `SYSTEM` callback hook, and clock preinit.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `SYSTEM` callback hook with NUL-terminated string."
)]
fn wasm_pointer_helpers_system_hook_and_clock_preinit() -> Result<()> {
    use coblang_rt::m12_abi::decode_pointer_slot_bytes;
    use coblang_rt::m13_abi::is_readable_wasm_linear_range;

    let _guard = lock_wasm_host_test();

    assert_eq!(
        decode_pointer_slot_bytes(&0x1234_5678_u32.to_ne_bytes(), 4),
        0x1234_5678
    );
    assert_eq!(decode_pointer_slot_bytes(&[1, 2], 4), 0);
    assert_eq!(
        decode_pointer_slot_bytes(&0x1122_3344_u64.to_ne_bytes(), 8),
        0x1122_3344
    );
    assert_eq!(decode_pointer_slot_bytes(&[1, 2, 3], 8), 0);

    assert!(!is_readable_wasm_linear_range(0, 4, 2));
    assert!(is_readable_wasm_linear_range(16, 0, 2));
    assert!(is_readable_wasm_linear_range(65_536, 65_536, 2));
    assert!(!is_readable_wasm_linear_range(65_537, 65_536, 2));
    assert!(!is_readable_wasm_linear_range(usize::MAX, 4, 2));

    assert_eq!(invoke_wasm_system_command("echo wasm"), None);
    register_wasm_system_command_hook(Some(mock_system_hook));
    let cmd_c = CString::new("echo wasm")
        .map_err(|e| coblang_common::CoblangError::Io(std::io::Error::other(e)))?;
    // SAFETY: `cmd_c` is a valid NUL-terminated C string.
    let rc_sys = unsafe { SYSTEM(cmd_c.as_ptr().cast::<u8>()) };
    assert_eq!(rc_sys, 42);
    register_wasm_system_command_hook(None);

    coblang_rt_wasm_set_unix_clock(1_735_689_600, 123_000);
    coblang_common::set_static_unix_clock_override(None);
    coblang_rt::coblang_rt_wasm_preinit();
    Ok(())
}

/// Exercises virtual POSIX descriptor table (`posix_open`/`posix_read`/`posix_write`/`posix_stat`/`posix_close`) over `MemoryVfs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `posix_*` functions in virtual VFS mode."
)]
fn wasm_posix_vfs_descriptor_table_lifecycle() -> Result<()> {
    use coblang_rt::cob_gcobol_posix_abi::{
        COB_POSIX_O_APPEND, COB_POSIX_O_CREAT, COB_POSIX_O_RDONLY, COB_POSIX_O_RDWR,
        COB_POSIX_O_TRUNC, COB_POSIX_O_WRONLY, CobPosixStatBuf, VirtualPosixFdTable, posix_close,
        posix_open, posix_read, posix_stat, posix_write,
    };

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    assert!(is_memory_vfs_mode_active());

    let mut tbl = VirtualPosixFdTable::default();
    assert_eq!(tbl.open_vfs("missing.bin", COB_POSIX_O_RDONLY), -1);
    assert_eq!(
        tbl.open_vfs("missing.bin", COB_POSIX_O_RDONLY | COB_POSIX_O_CREAT),
        -1
    );
    assert_eq!(tbl.read_fd(9999, &mut [0; 4]), -1);
    assert_eq!(tbl.write_fd(9999, b"X"), -1);
    assert_eq!(tbl.close_fd(9999), -1);

    let c_path = CString::new("vfs_posix.txt")
        .map_err(|e| coblang_common::CoblangError::Io(std::io::Error::other(e)))?;
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let wfd = unsafe {
        posix_open(
            c_path.as_ptr(),
            COB_POSIX_O_WRONLY | COB_POSIX_O_CREAT,
            0o644,
        )
    };
    assert!(wfd >= 1000);
    let mut tmp = [0_u8; 4];
    // SAFETY: `tmp` has 4 writable bytes; reading write-only descriptor returns `-1`.
    let rc_bad_rd = unsafe { posix_read(wfd, tmp.as_mut_ptr(), 4) };
    assert_eq!(rc_bad_rd, -1);
    // SAFETY: `b"PING"` is a valid 4-byte slice.
    let rc_wr = unsafe { posix_write(wfd, b"PING".as_ptr(), 4) };
    assert_eq!(rc_wr, 4);
    assert_eq!(posix_close(wfd), 0);

    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let afd = unsafe { posix_open(c_path.as_ptr(), COB_POSIX_O_RDWR | COB_POSIX_O_APPEND, 0) };
    // SAFETY: `b"!"` is a valid 1-byte slice.
    let rc_app = unsafe { posix_write(afd, b"!".as_ptr(), 1) };
    assert_eq!(rc_app, 1);
    assert_eq!(posix_close(afd), 0);

    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let rfd = unsafe { posix_open(c_path.as_ptr(), COB_POSIX_O_RDONLY, 0) };
    // SAFETY: Writing to read-only `rfd` returns `-1` cleanly.
    let rc_bad_wr = unsafe { posix_write(rfd, b"X".as_ptr(), 1) };
    assert_eq!(rc_bad_wr, -1);
    let mut rbuf = [0_u8; 5];
    // SAFETY: `rbuf` has 5 writable bytes.
    let rc_rd = unsafe { posix_read(rfd, rbuf.as_mut_ptr(), 5) };
    assert_eq!(rc_rd, 5);
    assert_eq!(&rbuf, b"PING!");
    assert_eq!(posix_close(rfd), 0);

    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let tfd = unsafe { posix_open(c_path.as_ptr(), COB_POSIX_O_RDWR | COB_POSIX_O_TRUNC, 0) };
    assert_eq!(posix_close(tfd), 0);

    let mut st = CobPosixStatBuf::default();
    // SAFETY: `c_path` and `&raw mut st` are valid for `size_of::<CobPosixStatBuf>()`.
    let rc_stat_ok =
        unsafe { posix_stat(c_path.as_ptr(), &raw mut st, size_of::<CobPosixStatBuf>()) };
    assert_eq!(rc_stat_ok, 0);
    assert_eq!(st.st_size, 0);
    let c_miss = CString::new("no_such_vfs.txt")
        .map_err(|e| coblang_common::CoblangError::Io(std::io::Error::other(e)))?;
    // SAFETY: `c_miss` and `&raw mut st` are valid pointers.
    let rc_stat_miss =
        unsafe { posix_stat(c_miss.as_ptr(), &raw mut st, size_of::<CobPosixStatBuf>()) };
    assert_eq!(rc_stat_miss, -1);

    let ntfd = tbl.open_vfs("vfs_posix.txt", COB_POSIX_O_RDONLY | COB_POSIX_O_TRUNC);
    assert!(ntfd >= 1000);
    // SAFETY: `"vfs_posix.txt"` is 13 valid ASCII bytes.
    let rc_unlink_vfs = unsafe { coblang_rt_vfs_unlink(b"vfs_posix.txt".as_ptr(), 13) };
    assert_eq!(rc_unlink_vfs, 0);
    assert_eq!(tbl.read_fd(ntfd, &mut [0; 4]), -1);
    assert_eq!(tbl.close_fd(ntfd), 0);

    set_force_memory_vfs_mode(false);
    // SAFETY: `tmp` (4 bytes) and `b"X"` (1 byte) are valid; unallocated fd `9999` returns `-1` when VFS mode is inactive.
    unsafe {
        assert_eq!(posix_read(9999, tmp.as_mut_ptr(), 1), -1);
        assert_eq!(posix_write(9999, b"X".as_ptr(), 1), -1);
    }
    coblang_rt_vfs_reset();
    Ok(())
}

/// Dummy zero-argument COBOL entrypoint used for `coblang_rt_register_static_entry` tests.
const extern "C" fn dummy_static_entry() -> i32 {
    0
}

/// Dummy uniform `CobolThunkFn` used for `coblang_rt_register_static_entry` tests.
///
/// # Arguments
///
/// * `_argc` - Argument count.
/// * `_argv` - Argument words pointer.
///
/// # Safety
///
/// Conforms to `CobolThunkFn`; ignores `_argv`.
#[expect(unsafe_code, reason = "Conforms to `CobolThunkFn` signature.")]
const unsafe extern "C" fn dummy_static_thunk(_argc: i32, _argv: *const u64) -> i64 {
    0
}

/// Exercises virtual `poll_stdin_byte`, built-in `CBL_*` thunk adapters, static entry registration, 32-bit `-3` pointer writeback, and `OsFile` virtual fds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI registration, `-3` returning writeback, and built-in thunk entrypoints."
)]
fn wasm_screen_poll_builtin_thunks_static_entry_and_posix_os_file() -> Result<()> {
    use coblang_rt::cob_gcobol_posix_abi::VirtualPosixFdTable;
    use coblang_rt::{
        coblang_rt_get_call_param, coblang_rt_register_static_entry,
        register_all_builtin_cbl_subroutines, with_c_abi_state,
    };
    use std::collections::VecDeque;

    let _guard = lock_wasm_host_test();
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    // SAFETY: `b"K"` is a valid 1-byte slice.
    let rc_feed_k = unsafe { coblang_rt_wasm_feed_stdin(b"K".as_ptr(), 1) };
    assert_eq!(rc_feed_k, 0);
    let mut look = VecDeque::new();
    assert_eq!(
        coblang_rt::screen_abi::poll_stdin_byte(-1, &mut look, 0).and_then(Result::ok),
        Some(b'K')
    );
    let _ignored = coblang_rt::screen_abi::poll_stdin_byte(-1, &mut look, 0);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();

    register_all_builtin_cbl_subroutines();
    assert_eq!(coblang_rt::cob_builtins_abi::builtin_zero_arg_entry(), 0);
    // SAFETY: Null `param_words` with `param_count == 2` is explicitly handled without dereferencing `param_words`.
    let rc_null_thunk = unsafe {
        coblang_rt::cob_builtins_abi::invoke_builtin_via_thunk("CBL_TOUPPER", 2, ptr::null())
    };
    assert_eq!(rc_null_thunk, 0);
    let sym = coblang_dynload::resolve_dynamic_module("CBL_TOUPPER", None)?;
    assert!(sym.has_thunk());
    assert_eq!(sym.call(), 0);
    let mut ab = *b"ab";
    // SAFETY: `CBL_TOUPPER` carries a uniform `CobolThunkFn`; `ab` is a valid 2-byte writable slice.
    let rc_up = unsafe { sym.call_with_args(&[ab.as_mut_ptr() as usize, 2]) }?;
    assert_eq!(rc_up, 0);
    assert_eq!(&ab, b"AB");

    // SAFETY: Exercises all null/empty/whitespace/thunk/duplicate branches of `coblang_rt_register_static_entry`.
    unsafe {
        coblang_rt_register_static_entry(ptr::null(), 4, Some(dummy_static_entry), None, None);
        coblang_rt_register_static_entry(b"X".as_ptr(), 0, Some(dummy_static_entry), None, None);
        coblang_rt_register_static_entry(b"X".as_ptr(), 1, None, None, None);
        coblang_rt_register_static_entry(b"   ".as_ptr(), 3, Some(dummy_static_entry), None, None);
        coblang_rt_register_static_entry(
            b"WASM_NO_TAB".as_ptr(),
            11,
            Some(dummy_static_entry),
            Some(dummy_static_thunk),
            None,
        );
        coblang_rt_register_static_entry(
            b"WASM_NO_TAB".as_ptr(),
            11,
            Some(dummy_static_entry),
            None,
            None,
        );
    }

    let mut ptr4 = [0_u8; 4];
    let mut pkt4 = [ptr4.as_mut_ptr() as usize as u64, 4, 0, 0, 0x1122_3344];
    with_c_abi_state(|st| {
        st.last_cobol_return = None;
        st.last_raw_ret64 = 0;
    });
    // SAFETY: `pkt4` is a valid 5-word `-3` returning packet pointing to 4-byte `ptr4`.
    let _ignored =
        unsafe { coblang_rt_get_call_param((-3_i64).cast_unsigned(), pkt4.as_mut_ptr()) };
    assert_eq!(u32::from_ne_bytes(ptr4), 0x1122_3344);
    let mut raw2 = [0_u8; 2];
    let mut pkt2 = [raw2.as_mut_ptr() as usize as u64, 2, 0, 0, 9];
    // SAFETY: `pkt2` is a valid 5-word `-3` returning packet with `dl = 2, dsl = 0`.
    let _ignored =
        unsafe { coblang_rt_get_call_param((-3_i64).cast_unsigned(), pkt2.as_mut_ptr()) };

    let tmp_os = std::env::temp_dir().join(format!("coblang-wasm-osfd-{}.tmp", std::process::id()));
    let mut tbl = VirtualPosixFdTable::default();
    let wf = std::fs::File::create(&tmp_os)?;
    let wfd = tbl.register_os_file(wf);
    assert_eq!(tbl.write_fd(wfd, b"OS"), 2);
    assert_eq!(tbl.close_fd(wfd), 0);
    let rf = std::fs::File::open(&tmp_os)?;
    let rfd = tbl.register_os_file(rf);
    let mut ob = [0_u8; 2];
    assert_eq!(tbl.read_fd(rfd, &mut ob), 2);
    assert_eq!(&ob, b"OS");
    assert_eq!(tbl.write_fd(rfd, b"NO"), -1);
    assert_eq!(tbl.close_fd(rfd), 0);
    let _ignored = std::fs::remove_file(&tmp_os);
    Ok(())
}

/// Builds an encoded [`coblang_rt_core::fileio_wire::FileConnectorWireSpec`] for `MemoryVfs` `fileio_abi` tests.
///
/// # Arguments
///
/// * `fc` - Connector index within unit `910`.
/// * `org` - File organization under test.
/// * `path` - Virtual file path inside `MemoryVfs`.
fn encode_vfs_connector_spec(
    fc: u32,
    org: coblang_hir::HirFileOrganization,
    path: &str,
) -> Vec<u8> {
    use coblang_hir::{
        HirFileAccessMode, HirFileLockMode, HirFileOptionality, HirFileOrganization, HirKeySegment,
        HirPrintAdvancingMode, HirRecordFormat,
    };
    use coblang_rt_core::fileio_wire::{
        FileConnectorWireSpec, WireAssignKind, WireConnectorIdentity, encode_file_connector_spec,
    };

    let pks = if org == HirFileOrganization::Indexed {
        vec![HirKeySegment {
            offset: 0,
            length: 4,
        }]
    } else {
        Vec::new()
    };
    encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 910,
            owner_fc: fc,
        },
        file_name: format!("VFS-F-{fc}"),
        organization: org,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(String::from(path)),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Default,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: pks,
        alternate_keys: Vec::new(),
    })
}

/// Exercises `Sequential`, `LineSequential`, `Relative`, and `Indexed` `fileio_abi` connectors and `DELETE FILE` backed by `MemoryVfs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_file_open`, `coblang_rt_file_close`, and `coblang_rt_file_delete_physical` over `MemoryVfs`."
)]
fn wasm_memory_vfs_fileio_abi_connectors_and_delete() {
    use coblang_hir::HirFileOrganization;
    use coblang_rt::fileio_abi::{
        coblang_rt_file_close, coblang_rt_file_delete_physical, coblang_rt_file_open,
    };

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);

    let specs = [
        encode_vfs_connector_spec(1, HirFileOrganization::Sequential, "vfs_m14_seq.dat"),
        encode_vfs_connector_spec(2, HirFileOrganization::LineSequential, "vfs_m14_ls.txt"),
        encode_vfs_connector_spec(3, HirFileOrganization::Relative, "vfs_m14_rel.dat"),
        encode_vfs_connector_spec(4, HirFileOrganization::Indexed, "vfs_m15_idx.dat"),
    ];
    let mut st = *b"00";
    for sb in &specs {
        // SAFETY: `sb` and 2-byte `st` are valid local buffers.
        unsafe {
            let _ignored = coblang_rt_file_open(
                sb.as_ptr(),
                sb.len(),
                ptr::null(),
                0,
                1,
                0,
                0,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
            let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 0);
            assert_eq!(&st, b"00");
        }
    }
    if let Some(seq_sb) = specs.first() {
        // SAFETY: Re-opens existing VFS sequential file in `Input` mode (`existed_before == true`), closes, and deletes it.
        unsafe {
            let _ignored = coblang_rt_file_open(
                seq_sb.as_ptr(),
                seq_sb.len(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
            let _ignored =
                coblang_rt_file_close(seq_sb.as_ptr(), seq_sb.len(), 0, st.as_mut_ptr(), 0);
            let _ignored = coblang_rt_file_delete_physical(
                seq_sb.as_ptr(),
                seq_sb.len(),
                ptr::null(),
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }
    }

    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
}

/// Exercises [`coblang_rt::rt_pal::RtLineStdinBufReader`], [`coblang_rt::rt_pal::rt_fs_read_prefix4`],
/// and [`coblang_rt::rt_pal::rt_pal_dynload_fs_probe`] across virtual and host filesystem modes.
///
/// # Errors
///
/// Returns `CoblangError` if temporary file I/O fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_wasm_feed_stdin` and `coblang_rt_vfs_mount` C-ABI staging."
)]
fn rt_pal_line_stdin_buf_reader_and_dynload_probe_coverage() -> Result<()> {
    use coblang_rt::rt_pal::{RtLineStdinBufReader, rt_fs_read_prefix4, rt_pal_dynload_fs_probe};
    use std::path::Path;

    let _guard = lock_wasm_host_test();
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    let payload = b"LINE1\nLINE2";
    // SAFETY: `payload` is a valid 11-byte slice.
    let rc_feed = unsafe { coblang_rt_wasm_feed_stdin(payload.as_ptr(), payload.len() as u64) };
    assert_eq!(rc_feed, 0);

    let mut rdr = RtLineStdinBufReader::default();
    assert_eq!(rdr.read(&mut [])?, 0);
    let mut two = [0_u8; 2];
    assert_eq!(rdr.read(&mut two)?, 2);
    assert_eq!(&two, b"LI");
    let mut rest1 = String::new();
    assert_eq!(rdr.read_line(&mut rest1)?, 4);
    assert_eq!(rest1, "NE1\n");
    let mut line2 = String::new();
    assert_eq!(rdr.read_line(&mut line2)?, 5);
    assert_eq!(line2, "LINE2");
    let mut eof_line = String::new();
    assert_eq!(rdr.read_line(&mut eof_line)?, 0);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();

    // Virtual VFS mode `rt_fs_read_prefix4` and `rt_pal_dynload_fs_probe`:
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Valid static byte slices for `coblang_rt_vfs_mount_file`.
    unsafe {
        assert_eq!(
            coblang_rt_vfs_mount_file(b"m.wasm".as_ptr(), 6, b"\0asm\x01".as_ptr(), 5),
            0
        );
        assert_eq!(
            coblang_rt_vfs_mount_file(b"short.bin".as_ptr(), 9, b"ab".as_ptr(), 2),
            0
        );
    }
    let probe = rt_pal_dynload_fs_probe();
    assert!((probe.is_file)(Path::new("m.wasm")));
    assert!((probe.is_dir)(Path::new(".")));
    assert!((probe.read_dir)(Path::new(".")).is_some());
    assert_eq!((probe.read_prefix4)(Path::new("m.wasm")), Some(*b"\0asm"));
    assert_eq!((probe.read_prefix4)(Path::new("short.bin")), None);
    assert_eq!((probe.read_prefix4)(Path::new("missing.wasm")), None);
    assert!(!(probe.current_dir)().as_os_str().is_empty());
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();

    // Native OS mode `rt_fs_read_prefix4`:
    let tmp_dir = std::env::temp_dir().join(format!("coblang-pfx4-{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir)?;
    let w_path = tmp_dir.join("ok.wasm");
    let s_path = tmp_dir.join("tiny.bin");
    std::fs::write(&w_path, b"\0asm\x01\x00\x00\x00")?;
    std::fs::write(&s_path, b"xy")?;
    assert_eq!(rt_fs_read_prefix4(&w_path), Some(*b"\0asm"));
    assert_eq!(rt_fs_read_prefix4(&s_path), None);
    assert_eq!(rt_fs_read_prefix4(&tmp_dir), None);
    let _ignored = std::fs::remove_dir_all(&tmp_dir);
    Ok(())
}

/// Monotonic counter disambiguating temporary directories in `wasm_host_abi_suite`.
static WASM_SUITE_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Thread-safe mock host environment map consulted when `lookup_mock_host_env` is installed.
static MOCK_HOST_ENV: Mutex<std::collections::BTreeMap<String, String>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Looks up `key` in [`MOCK_HOST_ENV`] for `coblang_common::register_host_env_lookup`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
fn lookup_mock_host_env(key: &str) -> Option<String> {
    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        .cloned()
}

/// Updates or removes `key` in [`MOCK_HOST_ENV`].
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - `Some(v)` to set, or `None` to remove.
fn set_mock_host_env(key: &str, val: Option<&str>) {
    let mut guard = MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(v) = val {
        let _ignored = guard.insert(String::from(key), String::from(v));
    } else {
        let _ignored = guard.remove(key);
    }
}

/// Creates a fresh isolated temporary directory for `wasm_host_abi_suite` tests.
///
/// # Arguments
///
/// * `tag` - Descriptive directory suffix.
///
/// # Errors
///
/// Returns `CoblangError` if `std::fs::create_dir_all` fails.
fn make_wasm_suite_temp_dir(tag: &str) -> Result<std::path::PathBuf> {
    let seq = WASM_SUITE_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("coblang-whost-{}-{tag}-{seq}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Spawns a background responder that watches `rpc_dir` for `*.req` files and writes queued `.done` payloads.
///
/// # Arguments
///
/// * `rpc_dir` - Directory watched for `.req` files.
/// * `responses` - Ordered raw `.done` file payloads to serve.
fn spawn_mock_rpc_responder(
    rpc_dir: std::path::PathBuf,
    responses: Vec<Vec<u8>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut queue: std::collections::VecDeque<Vec<u8>> = responses.into();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !queue.is_empty() && std::time::Instant::now() < deadline {
            if let Ok(entries) = std::fs::read_dir(&rpc_dir) {
                let mut reqs: Vec<std::path::PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("req"))
                    .collect();
                reqs.sort();
                for req_p in reqs {
                    if let Some(resp_bytes) = queue.pop_front() {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        let done_tmp = req_p.with_extension("done_tmp");
                        let done_p = req_p.with_extension("done");
                        let _ignored = std::fs::write(&done_tmp, &resp_bytes);
                        let _ignored = std::fs::rename(&done_tmp, &done_p);
                        let _ignored = std::fs::remove_file(&req_p);
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    })
}

/// Exercises `hex_encode_rpc_bytes`, `hex_decode_rpc_bytes`, `send_wasm_host_rpc_full_in_dir`, and `send_wasm_host_rpc_in_dir`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests invalid UTF-8 rejection on `coblang_rt_vfs_mount_file`."
)]
fn wasm_rpc_hex_and_full_in_dir_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::{
        hex_decode_rpc_bytes, hex_encode_rpc_bytes, send_wasm_host_rpc_full_in_dir,
        send_wasm_host_rpc_in_dir, set_wasm_host_spin_limits,
    };

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    let bad_utf8 = [0xFF_u8, 0xFE_u8];
    // SAFETY: `bad_utf8` is a valid 2-byte slice.
    let bad_rc = unsafe { coblang_rt_vfs_mount_file(bad_utf8.as_ptr(), 2, ptr::null(), 0) };
    assert_eq!(bad_rc, -1);

    assert_eq!(hex_encode_rpc_bytes(&[0x09, 0xAF, 0xF0]), "09aff0");
    assert_eq!(hex_decode_rpc_bytes(""), Some(Vec::new()));
    assert_eq!(hex_decode_rpc_bytes("a"), None);
    assert_eq!(hex_decode_rpc_bytes("abc"), None);
    assert_eq!(hex_decode_rpc_bytes("09afAF"), Some(vec![0x09, 0xAF, 0xAF]));
    assert_eq!(hex_decode_rpc_bytes("zz"), None);
    assert_eq!(hex_decode_rpc_bytes("0z"), None);

    let dir = make_wasm_suite_temp_dir("rpc_full")?;
    let bad_file = dir.join("not_a_dir");
    std::fs::write(&bad_file, b"file")?;
    coblang_rt_core::with_global_runtime(|rt| {
        rt.display_staging_mut().push_raw(b"RPC_K1");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
        );
        rt.display_staging_mut().push_raw(b"RPC_V1");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
        );
    });
    assert!(send_wasm_host_rpc_full_in_dir(&bad_file, "EXEC", "true", None, false).is_none());
    assert!(send_wasm_host_rpc_in_dir(&bad_file, "EXEC", "true", None, false).is_none());

    let timeout_dir = dir.join("timeout_rpc");
    std::fs::create_dir_all(&timeout_dir)?;
    set_wasm_host_spin_limits(2, 2);
    assert!(send_wasm_host_rpc_full_in_dir(&timeout_dir, "EXEC", "cmd", None, true).is_none());
    set_wasm_host_spin_limits(60_000, 5_000);

    let live_dir = dir.join("live_rpc");
    std::fs::create_dir_all(&live_dir)?;
    let worker = spawn_mock_rpc_responder(
        live_dir.clone(),
        vec![
            vec![0xFF, 0xFE],
            Vec::new(),
            b"bad_rc\n".to_vec(),
            b"0\n6f6b\n6572\n".to_vec(),
            b"3\n\n\n".to_vec(),
        ],
    );
    assert!(send_wasm_host_rpc_full_in_dir(&live_dir, "EXEC", "c1", None, false).is_none());
    assert!(send_wasm_host_rpc_full_in_dir(&live_dir, "EXEC", "c2", None, false).is_none());
    assert!(send_wasm_host_rpc_full_in_dir(&live_dir, "EXEC", "c3", None, false).is_none());
    assert_eq!(
        send_wasm_host_rpc_full_in_dir(&live_dir, "EXEC", "c4", Some(b"in"), true),
        Some((0, b"ok".to_vec(), b"er".to_vec()))
    );
    assert_eq!(
        send_wasm_host_rpc_in_dir(&live_dir, "EXEC", "c5", None, false),
        Some((3, Vec::new()))
    );
    let _ignored = worker.join();
    coblang_rt_core::with_global_runtime(coblang_rt_core::CobolRuntimeContext::tidy);
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `try_wasm_host_rpc_exec` and `try_wasm_host_rpc_waitpid` across unset, blank, error, and live RPC responses.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_rpc_exec_and_waitpid_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::{try_wasm_host_rpc_exec, try_wasm_host_rpc_waitpid};

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));

    let dir = make_wasm_suite_temp_dir("rpc_exec_wait")?;
    let bad_file = dir.join("bad_rpc_file");
    std::fs::write(&bad_file, b"x")?;
    let bad_file_s = bad_file.to_string_lossy().into_owned();
    let rpc_dir = dir.join("rpc");
    std::fs::create_dir_all(&rpc_dir)?;
    let rpc_dir_s = rpc_dir.to_string_lossy().into_owned();

    assert!(try_wasm_host_rpc_exec("echo", None, true).is_none());
    assert!(try_wasm_host_rpc_waitpid(0).is_none());
    assert!(try_wasm_host_rpc_waitpid(7).is_none());

    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some("   "));
    assert!(try_wasm_host_rpc_exec("echo", None, true).is_none());
    assert!(try_wasm_host_rpc_waitpid(7).is_none());

    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&bad_file_s));
    assert!(try_wasm_host_rpc_exec("echo", None, true).is_none());
    assert!(try_wasm_host_rpc_waitpid(7).is_none());

    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&rpc_dir_s));
    let worker = spawn_mock_rpc_responder(
        rpc_dir,
        vec![
            b"0\n41\n\n".to_vec(),
            b"0\n\n45\n".to_vec(),
            b"0\n42\n46\n".to_vec(),
            b"0\n\n\n".to_vec(),
            b"9\n776f\n7765\n".to_vec(),
        ],
    );
    assert_eq!(
        try_wasm_host_rpc_exec("c1", None, true),
        Some((0, vec![b'A']))
    );
    assert_eq!(
        try_wasm_host_rpc_exec("c2", None, false),
        Some((0, Vec::new()))
    );
    assert_eq!(
        try_wasm_host_rpc_exec("c3", None, false),
        Some((0, vec![b'B']))
    );
    assert_eq!(try_wasm_host_rpc_waitpid(7), Some(0));
    assert_eq!(try_wasm_host_rpc_waitpid(7), Some(9));
    let _ignored = worker.join();

    coblang_common::register_host_env_lookup(None);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `init_wasm_fork_replay_from_env`, `try_wasm_host_rpc_fork`, and fork-replay I/O suppression.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_rpc_fork_replay_and_parent_coverage() -> Result<()> {
    use coblang_rt::field_abi::flush_staged_display_to;
    use coblang_rt::wasm_host_abi::{
        active_wasm_guest_pid, drain_completed_wasm_fork_stdio, init_wasm_fork_replay_from_env,
        is_wasm_fork_replay_io_suppressed, set_wasm_guest_pid_override, try_wasm_host_rpc_fork,
    };

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));

    let dir = make_wasm_suite_temp_dir("rpc_fork")?;
    let bad_file = dir.join("bad_rpc_file");
    std::fs::write(&bad_file, b"x")?;
    let bad_file_s = bad_file.to_string_lossy().into_owned();
    let rpc_dir = dir.join("rpc");
    std::fs::create_dir_all(&rpc_dir)?;
    let rpc_dir_s = rpc_dir.to_string_lossy().into_owned();

    assert!(try_wasm_host_rpc_fork().is_none());
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some("   "));
    assert!(try_wasm_host_rpc_fork().is_none());
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&bad_file_s));
    assert!(try_wasm_host_rpc_fork().is_none());

    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&rpc_dir_s));
    let worker = spawn_mock_rpc_responder(
        rpc_dir,
        vec![
            b"0\n\n\n".to_vec(),
            b"444\n\n\n".to_vec(),
            b"555\n\n\n".to_vec(),
        ],
    );
    init_wasm_fork_replay_from_env();
    assert!(!is_wasm_fork_replay_io_suppressed());
    assert_eq!(try_wasm_host_rpc_fork(), None);
    assert_eq!(try_wasm_host_rpc_fork(), Some(444));

    set_mock_host_env("COBLANG_WASM_FORK_TARGET_SEQ", Some("2"));
    set_mock_host_env("COBLANG_WASM_FORK_PARENT_PID", Some("0"));
    init_wasm_fork_replay_from_env();
    assert!(is_wasm_fork_replay_io_suppressed());

    set_mock_host_env("COBLANG_WASM_FORK_PARENT_PID", Some("888"));
    init_wasm_fork_replay_from_env();
    assert_eq!(active_wasm_guest_pid(), 888);
    let (mut out_w, mut err_w) = (Vec::new(), Vec::new());
    assert_eq!(flush_staged_display_to(0, 1, &mut out_w, &mut err_w), 0);
    drain_completed_wasm_fork_stdio();
    assert_eq!(try_wasm_host_rpc_fork(), Some(555));
    assert_eq!(try_wasm_host_rpc_fork(), Some(0));
    assert!(!is_wasm_fork_replay_io_suppressed());
    let _ignored = worker.join();

    coblang_common::register_host_env_lookup(None);
    set_wasm_guest_pid_override(0);
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `drain_completed_wasm_fork_stdio` sidecar discovery, rename failure, malformed payloads, and draining.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Reads drained virtual stdout/stderr via `coblang_rt_wasm_take_*`."
)]
fn wasm_drain_completed_fork_stdio_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::drain_completed_wasm_fork_stdio;

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));

    drain_completed_wasm_fork_stdio();
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some("   "));
    drain_completed_wasm_fork_stdio();
    set_mock_host_env(
        "COBLANG_WASM_HOST_RPC_DIR",
        Some("/definitely/missing/rpc_drain_999"),
    );
    drain_completed_wasm_fork_stdio();

    let dir = make_wasm_suite_temp_dir("drain_stdio")?;
    std::fs::write(dir.join("other.done"), b"61\n62\n")?;
    std::fs::write(dir.join("fork_stdio_1.txt"), b"61\n62\n")?;
    std::fs::write(dir.join("fork_stdio_2.done"), b"61\n62\n")?;
    let blocking_claim = dir.join("fork_stdio_2.drain");
    std::fs::create_dir_all(&blocking_claim)?;
    std::fs::write(blocking_claim.join("keep"), b"x")?;
    std::fs::write(dir.join("fork_stdio_3.done"), [0xFF_u8, 0xFE_u8])?;
    std::fs::write(dir.join("fork_stdio_4.done"), b"\n\n")?;
    std::fs::write(dir.join("fork_stdio_5.done"), b"zz\nzz\n")?;
    std::fs::write(dir.join("fork_stdio_6.done"), b"6f7574\n657272\n")?;

    let dir_s = dir.to_string_lossy().into_owned();
    set_mock_host_env("COBLANG_WASM_HOST_RPC_DIR", Some(&dir_s));
    drain_completed_wasm_fork_stdio();

    let mut out_buf = [0_u8; 16];
    let mut err_buf = [0_u8; 16];
    let (mut out_n, mut err_n) = (0_u64, 0_u64);
    // SAFETY: Stack buffers and length slots are valid writable storage.
    unsafe {
        assert_eq!(
            coblang_rt_wasm_take_stdout(out_buf.as_mut_ptr(), 16, &raw mut out_n),
            0
        );
        assert_eq!(
            coblang_rt_wasm_take_stderr(err_buf.as_mut_ptr(), 16, &raw mut err_n),
            0
        );
    }
    assert_eq!(out_buf.get(..3), Some(b"out".as_slice()));
    assert_eq!(err_buf.get(..3), Some(b"err".as_slice()));

    coblang_common::register_host_env_lookup(None);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `with_wasm_fs_lock_table`, `acquire_wasm_fs_flock_in`, `try_acquire_wasm_fs_record_lock_in`, and lock purging.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_fs_lock_table_flock_and_record_locks_coverage() -> Result<()> {
    use coblang_rt::wasm_host_abi::{
        acquire_wasm_fs_flock_in, normalize_wasm_lock_key, purge_current_pid_wasm_fs_locks_in,
        release_wasm_fs_flock_in, release_wasm_fs_record_lock_in, set_wasm_host_spin_limits,
        try_acquire_wasm_fs_record_lock_in,
    };
    use std::path::Path;

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    assert_eq!(
        normalize_wasm_lock_key(Path::new("./rec.dat")),
        normalize_wasm_lock_key(Path::new("rec.dat"))
    );

    let dir = make_wasm_suite_temp_dir("fs_locks")?;
    let bad_root = dir.join("bad_root_file");
    std::fs::write(&bad_root, b"x")?;
    assert!(acquire_wasm_fs_flock_in(&bad_root, "k", true).is_none());

    let lock_root = dir.join("locks");
    std::fs::create_dir_all(lock_root.join(".mtx"))?;
    let malformed = "\nF\tk1\nF\tk1\tbadpid\t1\t1\nF\tk1\t99\nF\tk1\t99\tbadtok\t1\nF\tk1\t99\t1\n";
    std::fs::write(lock_root.join("locks.tsv"), malformed)?;

    set_wasm_host_spin_limits(2, 2);
    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(101);
    let t_sh1 = acquire_wasm_fs_flock_in(&lock_root, "k_sh", false);
    assert!(t_sh1.is_some());
    let t_sh2 = acquire_wasm_fs_flock_in(&lock_root, "k_sh", false);
    assert!(t_sh2.is_some());
    assert!(acquire_wasm_fs_flock_in(&lock_root, "k_sh", true).is_none());
    let t_ex = acquire_wasm_fs_flock_in(&lock_root, "k_ex", true);
    assert!(t_ex.is_some());
    assert!(acquire_wasm_fs_flock_in(&lock_root, "k_ex", false).is_none());

    release_wasm_fs_flock_in(&lock_root, 0);
    release_wasm_fs_flock_in(&lock_root, t_sh1.unwrap_or(0));

    let data_p = Path::new("table.dat");
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, false
    ));
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, false
    ));
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, true
    ));

    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(202);
    assert!(!try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, false
    ));
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 20, false
    ));

    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(101);
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 20, false
    ));
    assert!(!try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 20, true
    ));
    release_wasm_fs_record_lock_in(&lock_root, data_p, 10);
    release_wasm_fs_flock_in(&lock_root, t_sh2.unwrap_or(0));

    purge_current_pid_wasm_fs_locks_in(Path::new("/definitely/missing/lock_dir_999"));
    purge_current_pid_wasm_fs_locks_in(&lock_root);
    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(202);
    assert!(try_acquire_wasm_fs_record_lock_in(
        &lock_root, data_p, 10, true
    ));
    purge_current_pid_wasm_fs_locks_in(&lock_root);

    coblang_rt::wasm_host_abi::set_wasm_guest_pid_override(0);
    set_wasm_host_spin_limits(60_000, 5_000);
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `rt_pal` virtual stdio, `MemoryVfs` & native filesystem helpers, and `notify_headless_pty_accept_ready`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem operations fail.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_pal_virtual_stdio_vfs_and_screen_headless_coverage() -> Result<()> {
    use coblang_rt::rt_pal::{
        rt_fs_append, rt_fs_canonicalize_or_normalize, rt_fs_copy, rt_fs_create_dir,
        rt_fs_create_dir_all, rt_fs_file_len, rt_fs_is_dir, rt_fs_read_dir, rt_fs_read_to_string,
        rt_fs_remove_dir, rt_fs_remove_file, rt_fs_rename, rt_fs_set_len, rt_fs_write, rt_stderr,
        rt_stdin, rt_stdout,
    };
    use coblang_rt::screen_abi::notify_headless_pty_accept_ready;
    use std::path::Path;

    let _guard = lock_wasm_host_test();
    set_virtual_stdio_enabled(false);
    assert_eq!(rt_stdin().read(&mut [])?, 0);

    reset_virtual_stdio_buffers();
    set_virtual_stdio_enabled(true);
    assert_eq!(rt_stdout().write(b"vo")?, 2);
    rt_stdout().flush()?;
    assert_eq!(rt_stderr().write(b"ve")?, 2);
    rt_stderr().flush()?;

    MOCK_HOST_ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    coblang_common::register_host_env_lookup(Some(lookup_mock_host_env));
    set_mock_host_env("COBLANG_HEADLESS_PTY", Some("1"));
    let mut lookahead = std::collections::VecDeque::from(*b"A");
    notify_headless_pty_accept_ready(-1, &mut lookahead);
    lookahead.clear();
    notify_headless_pty_accept_ready(-1, &mut lookahead);
    assert!(lookahead.is_empty());
    coblang_rt::feed_virtual_stdin_bytes(b"Z");
    notify_headless_pty_accept_ready(-1, &mut lookahead);
    assert_eq!(lookahead.pop_front(), Some(b'Z'));
    coblang_common::register_host_env_lookup(None);
    set_virtual_stdio_enabled(false);
    reset_virtual_stdio_buffers();

    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    let dir = make_wasm_suite_temp_dir("rt_pal_vfs")?;
    assert!(rt_fs_is_dir(Path::new(".")));
    assert!(rt_fs_is_dir(&dir));
    assert!(!rt_fs_is_dir(Path::new("no_such_vfs_dir_999")));
    rt_fs_create_dir(Path::new("vdir"))?;
    rt_fs_create_dir_all(Path::new("vdir/a/b"))?;
    rt_fs_remove_dir(Path::new("vdir/a/b"))?;
    rt_fs_write(Path::new("vf.txt"), b"hi")?;
    rt_fs_append(Path::new("vf.txt"), b"!")?;
    assert_eq!(rt_fs_file_len(Path::new("vf.txt")), Some(3));
    rt_fs_set_len(Path::new("vf.txt"), 2)?;
    assert_eq!(rt_fs_copy(Path::new("vf.txt"), Path::new("vf2.txt"))?, 2);
    assert!(rt_fs_copy(Path::new("missing_vfs"), Path::new("vf3.txt")).is_err());
    rt_fs_rename(Path::new("vf2.txt"), Path::new("vf_ren.txt"))?;
    assert!(rt_fs_rename(Path::new("missing_vfs"), Path::new("x")).is_err());
    rt_fs_remove_file(Path::new("vf_ren.txt"))?;
    assert!(rt_fs_remove_file(Path::new("missing_vfs")).is_err());
    assert!(rt_fs_append(Path::new("vf.txt/child"), b"x").is_err());
    assert!(rt_fs_set_len(Path::new("vf.txt/child"), 4).is_err());
    rt_fs_write(Path::new("bad_utf8.bin"), &[0xFF, 0xFE])?;
    assert!(rt_fs_read_to_string(Path::new("bad_utf8.bin")).is_err());

    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    let nested = dir.join("a/b");
    rt_fs_create_dir_all(&nested)?;
    std::fs::write(dir.join("child.txt"), b"ok")?;
    assert_ne!(rt_fs_read_dir(&dir)?.len(), 0);
    assert!(rt_fs_read_dir(&dir.join("missing_sub")).is_err());
    assert!(!rt_fs_canonicalize_or_normalize(&dir).as_os_str().is_empty());
    assert!(
        !rt_fs_canonicalize_or_normalize(Path::new("/definitely/missing/canon_999"))
            .as_os_str()
            .is_empty()
    );
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `CBL_OPEN_FILE` missing-file hints and `CBL_CREATE_FILE`/`CBL_WRITE_FILE`/`CBL_READ_FILE` in `MemoryVfs` mode.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_*_FILE` C-ABI byte-stream entrypoints in `MemoryVfs` mode."
)]
fn cbl_byte_stream_memory_vfs_rw_coverage() {
    use coblang_rt::CBL_OPEN_FILE;

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Stack buffers and NUL-terminated filenames remain valid throughout every call.
    unsafe {
        let mut h = [0_u8; 4];
        let (read_only_mode, zero) = (1_u8, 0_u8);
        let miss = c"missing_vfs_cbl.dat";
        assert_eq!(
            CBL_OPEN_FILE(
                miss.as_ptr().cast(),
                &raw const read_only_mode,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            35
        );
        let miss_b = b"missing_vfs_cbl.dat";
        let args = [
            miss_b.as_ptr() as usize,
            (&raw const read_only_mode) as usize,
            (&raw const zero) as usize,
            (&raw const zero) as usize,
            h.as_mut_ptr() as usize,
        ];
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_OPEN_FILE",
                &args,
                &[miss_b.len(), 1, 1, 1, 4],
                &[0, 0, 0, 0, 0],
            ),
            Some(0x0d39)
        );
    }
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
}

/// Exercises `CBL_CREATE_FILE`, `CBL_WRITE_FILE`, and `CBL_READ_FILE` append, size query, and EOF paths in `MemoryVfs` mode.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_*_FILE` C-ABI byte-stream entrypoints in `MemoryVfs` mode."
)]
fn cbl_byte_stream_memory_vfs_create_write_read_coverage() {
    use coblang_rt::{CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_READ_FILE, CBL_WRITE_FILE};

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Stack buffers and NUL-terminated filenames remain valid throughout every call.
    unsafe {
        let mut h = [0_u8; 4];
        let (mode_rw, zero, f128) = (3_u8, 0_u8, 128_u8);
        let vname = c"vfs_cbl_ok.dat";
        assert_eq!(
            CBL_CREATE_FILE(
                vname.as_ptr().cast(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        let (off0, off_eof) = (0_u64.to_ne_bytes(), 16_u64.to_ne_bytes());
        let (cnt4, cnt0) = (4_u32.to_ne_bytes(), 0_u32.to_ne_bytes());
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt4.as_ptr(),
                &raw const zero,
                b"ABCD".as_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt4.as_ptr(),
                &raw const f128,
                b"EFGH".as_ptr()
            ),
            0
        );
        let (mut sz_out, mut rcnt, mut rbuf) = ([0_u8; 8], cnt4, [0_u8; 4]);
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                sz_out.as_mut_ptr(),
                rcnt.as_mut_ptr(),
                &raw const f128,
                ptr::null_mut()
            ),
            0
        );
        assert_eq!(u64::from_ne_bytes(sz_out), 8);
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const zero,
                rbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                off_eof.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const zero,
                rbuf.as_mut_ptr()
            ),
            10
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt0.as_ptr(),
                &raw const zero,
                ptr::null()
            ),
            0
        );
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
    }
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
}

/// Exercises `CBL_READ_FILE` and `CBL_WRITE_FILE` read-only, unlinked, and ancestor-conflict error branches in `MemoryVfs` mode.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_*_FILE` error branches in `MemoryVfs` mode."
)]
fn cbl_byte_stream_memory_vfs_error_coverage() {
    use coblang_rt::{
        CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_OPEN_FILE, CBL_READ_FILE, CBL_WRITE_FILE,
    };

    let _guard = lock_wasm_host_test();
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    // SAFETY: Stack buffers and NUL-terminated filenames remain valid throughout every call.
    unsafe {
        let (mut h, mut h_ro) = ([0_u8; 4], [0_u8; 4]);
        let (read_only_mode, mode_rw, zero) = (1_u8, 3_u8, 0_u8);
        let off0 = 0_u64.to_ne_bytes();
        let (mut rcnt, cnt0) = (4_u32.to_ne_bytes(), 0_u32.to_ne_bytes());
        let mut rbuf = [0_u8; 4];
        let vname = c"vfs_cbl_ro.dat";
        assert_eq!(
            CBL_CREATE_FILE(
                vname.as_ptr().cast(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
        assert_eq!(
            CBL_OPEN_FILE(
                vname.as_ptr().cast(),
                &raw const read_only_mode,
                &raw const zero,
                &raw const zero,
                h_ro.as_mut_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h_ro.as_ptr(),
                off0.as_ptr(),
                rcnt.as_ptr(),
                &raw const zero,
                b"WXYZ".as_ptr()
            ),
            30
        );
        assert_eq!(coblang_rt_vfs_unlink(b"vfs_cbl_ro.dat".as_ptr(), 14), 0);
        assert_eq!(
            CBL_READ_FILE(
                h_ro.as_ptr(),
                off0.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const zero,
                rbuf.as_mut_ptr()
            ),
            30
        );
        assert_eq!(CBL_CLOSE_FILE(h_ro.as_ptr()), 0);

        let anc_child = c"anc_cbl/sub.dat";
        assert_eq!(
            CBL_CREATE_FILE(
                anc_child.as_ptr().cast(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        assert_eq!(coblang_rt_vfs_unlink(b"anc_cbl/sub.dat".as_ptr(), 15), 0);
        assert_eq!(
            coblang_rt_vfs_mount_file(b"anc_cbl".as_ptr(), 7, b"x".as_ptr(), 1),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                cnt0.as_ptr(),
                &raw const zero,
                ptr::null()
            ),
            30
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                off0.as_ptr(),
                rcnt.as_ptr(),
                &raw const zero,
                b"ABCD".as_ptr()
            ),
            30
        );
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
    }
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
}

/// Exercises `OsFile` `seek` failure (`u64::MAX`) and `CBL_FLUSH_FILE` in `CBL_READ_FILE` and `CBL_WRITE_FILE`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_*_FILE` OS seek failure branches."
)]
fn cbl_byte_stream_os_seek_error_coverage() -> Result<()> {
    use coblang_rt::{
        CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_FLUSH_FILE, CBL_READ_FILE, CBL_WRITE_FILE,
    };

    let _guard = lock_wasm_host_test();
    set_force_memory_vfs_mode(false);
    let dir = make_wasm_suite_temp_dir("cbl_os_seek")?;
    let os_file = dir.join("seek.dat");
    let mut os_nul = os_file.to_string_lossy().into_owned().into_bytes();
    os_nul.push(0);
    // SAFETY: Stack buffers and NUL-terminated path remain valid.
    unsafe {
        let mut h = [0_u8; 4];
        let (mode_rw, zero) = (3_u8, 0_u8);
        assert_eq!(
            CBL_CREATE_FILE(
                os_nul.as_ptr(),
                &raw const mode_rw,
                &raw const zero,
                &raw const zero,
                h.as_mut_ptr()
            ),
            0
        );
        let bad_off = u64::MAX.to_ne_bytes();
        let mut cnt4 = 4_u32.to_ne_bytes();
        let mut buf = [0_u8; 4];
        assert_eq!(
            CBL_READ_FILE(
                h.as_ptr(),
                bad_off.as_ptr(),
                cnt4.as_mut_ptr(),
                &raw const zero,
                buf.as_mut_ptr()
            ),
            30
        );
        assert_eq!(
            CBL_WRITE_FILE(
                h.as_ptr(),
                bad_off.as_ptr(),
                cnt4.as_ptr(),
                &raw const zero,
                buf.as_ptr()
            ),
            30
        );
        assert_eq!(CBL_FLUSH_FILE(h.as_ptr()), 0);
        assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
    }
    assert_eq!(
        coblang_rt::cob_builtins_abi::cbl_flush_result_to_status(&Ok(())),
        0
    );
    assert_eq!(
        coblang_rt::cob_builtins_abi::cbl_flush_result_to_status(&Err(std::io::Error::other(
            "flush err"
        ))),
        30
    );
    let _ignored = std::fs::remove_dir_all(&dir);
    Ok(())
}
