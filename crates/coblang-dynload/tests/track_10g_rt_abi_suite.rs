//! Integration test suite exercising Track 10G C-ABI lifecycle, system builtins, POSIX shims,
//! `CobFieldAttr` conversions, and `m11_abi` dynamic entry/external resolution.

use std::ffi::c_char;
use std::fs;
use std::io::Read;
use std::sync::{Mutex, MutexGuard, OnceLock};

use coblang_common::{DigitCount, ScaleFactor};
use coblang_hir::{
    BinaryEndianness, HirFileAccessMode, HirFileLockMode, HirFileOptionality, HirFileOrganization,
    HirPrintAdvancingMode, HirRecordFormat, HirType, Signedness, TruncationPolicy,
};
use coblang_rt::cob_builtins_abi::{
    CBL_ERROR_PROC, CBL_EXIT_PROC, CBL_FREE_MEM, CBL_GC_GETOPT, CBL_GC_HOSTED, CBL_GC_WAITPID,
    CBL_OC_HOSTED, COB_X91_FILE_BRIDGE_MAGIC, CobX91FileBridge, HOSTED_ERRNO_BIG_ENDIAN, SYSTEM,
    decode_sleep_u64, dispatch_builtin_from_call_invoke, dispatch_x91_builtin,
    encode_instab_preserving_tabs, error_proc_with_sizes, exit_proc_with_sizes, getopt_with_meta,
    has_unescaped_ls_nulls_control_byte, hosted_cobol_errno_ptr, hosted_with_sizes,
    is_x91_target_name, nanosleep_with_meta, parse_getopt_long_table, read_signed_int_sized,
    refresh_open_x91_line_seq_file, resolve_invoke_scalar_arg, sleep_with_meta,
    sync_hosted_errno_after_c_call, sync_hosted_errno_before_c_call,
    try_dispatch_builtin_with_meta, write_signed_int_sized,
};
use coblang_rt::cob_gcobol_posix_abi::{
    HostedStdioKind, decode_wait_status, hosted_errno_ptr, hosted_stdio_ptr, hosted_tz_globals,
    posix_fork_flushed, posix_waitpid_status,
};
use coblang_rt::cob_lifecycle_abi::{CAbiRuntimeState, with_c_abi_state};
use coblang_rt::cob_types::{
    COB_FLAG_BINARY_SWAP, COB_FLAG_HAVE_SIGN, COB_FLAG_REAL_BINARY, COB_TYPE_ALPHANUMERIC,
    COB_TYPE_NUMERIC_BINARY, COB_TYPE_NUMERIC_COMP5, COB_TYPE_NUMERIC_DOUBLE,
    COB_TYPE_NUMERIC_FLOAT, CobField, CobFieldAttr, CobFile, cob_attr_to_move_desc,
    is_numeric_cob_type,
};
use coblang_rt::m11_abi::{
    arm_x91_bad_char_fstat, coblang_rt_check_based, coblang_rt_resolve_entry,
    coblang_rt_resolve_external, poll_armed_x91_bad_char_fstat,
};
use coblang_rt_core::fileio_wire::{
    FileConnectorWireSpec, WireAssignKind, WireConnectorIdentity, encode_file_connector_spec,
};
use coblang_rt_core::with_global_runtime;

/// Serializes process-global runtime state and `fork()` tests within this suite.
fn serial_lock() -> MutexGuard<'static, ()> {
    /// Process-wide test serialization mutex.
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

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
const extern "C" fn sample_entry_fn() -> i32 {
    0
}

/// Dummy callback target for `CBL_EXIT_PROC` and `CBL_ERROR_PROC` registration tests.
const extern "C" fn dummy_proc_cb() -> i32 {
    0
}

/// Builds a `38`-byte COBOL `OPTIONRECORD` entry for `CBL_GC_GETOPT` tests.
///
/// # Arguments
///
/// * `name` - Test `&[u8]` name argument.
/// * `has_val` - Test `u8` has val argument.
/// * `val_ptr` - Test `usize` val ptr argument.
/// * `val` - Test `[u8; 4]` val argument.
fn make_longopt_record(name: &[u8], has_val: u8, val_ptr: usize, val: [u8; 4]) -> [u8; 38] {
    let mut rec = [b' '; 38];
    for (d, &s) in rec.iter_mut().take(25).zip(name.iter()) {
        *d = s;
    }
    if let Some(hv) = rec.get_mut(25) {
        *hv = has_val;
    }
    let ptr_b = val_ptr.to_ne_bytes();
    for (d, &s) in rec.iter_mut().skip(26).take(8).zip(ptr_b.iter()) {
        *d = s;
    }
    for (d, &s) in rec.iter_mut().skip(34).take(4).zip(val.iter()) {
        *d = s;
    }
    rec
}

/// Spawns the current test binary with `--test-threads=1 --exact isolated_fork_and_exit_worker`
/// so POSIX `fork()` and process-exit paths run in a strictly single-threaded process.
///
/// # Arguments
///
/// * `mode` - Test `&str` mode argument.
fn run_isolated_worker(mode: &str) -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return -1;
    };
    std::process::Command::new(exe)
        .env("TRACK_10G_WORKER_MODE", mode)
        .args([
            "--test-threads=1",
            "--ignored",
            "--exact",
            "isolated_fork_and_exit_worker",
            "--nocapture",
        ])
        .output()
        .ok()
        .and_then(|o| o.status.code())
        .unwrap_or(-1)
}

/// Single-threaded worker entrypoint executing `fork()` and `std::process::exit` branches safely.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[ignore = "invoked via --ignored in isolated single-threaded subprocess"]
#[expect(
    unsafe_code,
    reason = "Executes single-threaded `fork()` and `COB_SIGNAL_REGIME` tests when `TRACK_10G_WORKER_MODE` is set."
)]
fn isolated_fork_and_exit_worker() {
    let _serial = serial_lock();
    let Ok(mode) = std::env::var("TRACK_10G_WORKER_MODE") else {
        return;
    };
    match mode.as_str() {
        "posix_fork" => {
            let pid = posix_fork_flushed();
            #[cfg(unix)]
            {
                if pid == 0 {
                    std::process::exit(17);
                }
                assert_eq!(posix_waitpid_status(pid), 17);
            }
            #[cfg(windows)]
            {
                assert_eq!(pid, -1);
                assert_eq!(posix_waitpid_status(1234), -1);
            }
        }
        "cbl_fork" => {
            // SAFETY: Zero-argument `CBL_GC_FORK` dispatch in single-threaded worker.
            let pid = unsafe { try_dispatch_builtin_with_meta("CBL_GC_FORK", &[], &[], &[]) }
                .unwrap_or(-1);
            #[cfg(unix)]
            {
                if pid == 0 {
                    std::process::exit(23);
                }
                let pid_bytes = pid.to_ne_bytes();
                // SAFETY: Validated 4-byte `pid_bytes`.
                let rc_wait = unsafe { CBL_GC_WAITPID(pid_bytes.as_ptr()) };
                assert_eq!(rc_wait, 23);
            }
            #[cfg(windows)]
            {
                assert_eq!(pid, -1);
                let pid_bytes = 1234_i32.to_ne_bytes();
                // SAFETY: Validated 4-byte `pid_bytes`.
                let rc_wait = unsafe { CBL_GC_WAITPID(pid_bytes.as_ptr()) };
                assert_eq!(rc_wait, -1);
            }
        }
        "sig_regime" => {
            // SAFETY: Single-threaded worker process.
            unsafe {
                std::env::set_var("COB_SIGNAL_REGIME", "0");
            }
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = false;
            });
            // SAFETY: Ignores `SIGSEGV` (`11`) while exercising `raise(11)`.
            unsafe {
                let _ignored = signal(11, 1);
                let rc = coblang_rt_check_based(
                    core::ptr::null(),
                    b"t.cob:4".as_ptr(),
                    7,
                    b"R".as_ptr(),
                    1,
                    b"I".as_ptr(),
                    1,
                );
                assert_eq!(rc, 1);
            }
        }
        "ext_fatal" => {
            let init = *b"12345678";
            // SAFETY: Valid 8-byte external creation followed by fatal larger request.
            unsafe {
                let _ignored =
                    coblang_rt_resolve_external(b"M11_EXT_SZ\t".as_ptr(), 11, 8, init.as_ptr(), 8);
            }
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.set_c_host_active();
            });
            // SAFETY: Exits worker with status `1` on external size mismatch.
            unsafe {
                let _ignored = coblang_rt_resolve_external(
                    b"M11_EXT_SZ".as_ptr(),
                    10,
                    16,
                    core::ptr::null(),
                    0,
                );
            }
        }
        _ => {}
    }
}

/// Exercises `hosted_errno_ptr`, `hosted_stdio_ptr`, `hosted_tz_globals`, `posix_fork_flushed`,
/// `posix_waitpid_status`, and `decode_wait_status` across all branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn hosted_globals_and_fork_waitpid_branches() {
    let _serial = serial_lock();
    let ep = hosted_errno_ptr();
    assert!(!ep.is_null());
    assert!(!hosted_stdio_ptr(HostedStdioKind::Stdin).is_null());
    assert!(!hosted_stdio_ptr(HostedStdioKind::Stdout).is_null());
    assert!(!hosted_stdio_ptr(HostedStdioKind::Stderr).is_null());
    let (tzp, _tz_secs, _dl) = hosted_tz_globals();
    assert!(!tzp.is_null());

    assert_eq!(decode_wait_status(42 << 8), 42);
    assert_eq!(decode_wait_status(9), -9);
    assert_eq!(posix_waitpid_status(0), -1);
    assert_eq!(posix_waitpid_status(-5), -1);
    assert_eq!(posix_waitpid_status(i32::MAX), -1);
    assert_eq!(run_isolated_worker("posix_fork"), 0);
}

/// Exercises `default_alphanumeric`, `is_numeric_cob_type`, and `COB_FLAG_REAL_BINARY` / `COB_TYPE_NUMERIC_COMP5` paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn cob_field_attr_defaults_and_real_binary_branches() {
    let _serial = serial_lock();
    let def = CobFieldAttr::default_alphanumeric();
    assert_eq!(def.field_type, COB_TYPE_ALPHANUMERIC);
    assert!(!is_numeric_cob_type(def.field_type));
    assert!(is_numeric_cob_type(COB_TYPE_NUMERIC_COMP5));
    assert!(is_numeric_cob_type(COB_TYPE_NUMERIC_FLOAT));
    assert!(is_numeric_cob_type(COB_TYPE_NUMERIC_DOUBLE));

    let real_bin_attr = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_BINARY,
        digits: 5,
        scale: 0,
        flags: COB_FLAG_REAL_BINARY | COB_FLAG_HAVE_SIGN,
        pic_ptr: core::ptr::null(),
    };
    let desc_real = cob_attr_to_move_desc(4, real_bin_attr);
    assert_eq!(
        desc_real.ty,
        HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(5).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        }
    );

    let comp5_attr = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_COMP5,
        digits: 4,
        scale: 0,
        flags: 0,
        pic_ptr: core::ptr::null(),
    };
    let desc_c5 = cob_attr_to_move_desc(2, comp5_attr);
    assert_eq!(
        desc_c5.ty,
        HirType::BinaryInt {
            byte_width: 2,
            digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        }
    );

    let pic_bin_attr = CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_BINARY,
        digits: 4,
        scale: 0,
        flags: COB_FLAG_BINARY_SWAP,
        pic_ptr: core::ptr::null(),
    };
    let desc_pic = cob_attr_to_move_desc(2, pic_bin_attr);
    assert_eq!(
        desc_pic.ty,
        HirType::BinaryInt {
            byte_width: 2,
            digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::TruncateToPic,
        }
    );
}

/// Exercises `arm_x91_bad_char_fstat` and `coblang_rt_check_based` offset branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `coblang_rt_check_based` in integration test."
)]
fn check_based_x91_status_offset_branches() {
    let _serial = serial_lock();
    assert_eq!(sample_entry_fn(), 0);
    arm_x91_bad_char_fstat(0, -1, 0);
    poll_armed_x91_bad_char_fstat();
    let mut st_buf = *b"00";
    let other_buf = *b"00";
    let tmp_path = std::env::temp_dir().join("coblang_m11_x91_cov.dat");
    let _ignored = fs::write(&tmp_path, b"ABCD\n");
    for cand in [std::path::Path::new(""), tmp_path.as_path()] {
        if let Ok(mut f) = fs::File::open(cand) {
            #[cfg(unix)]
            let raw_fd = {
                use std::os::fd::AsRawFd;
                f.as_raw_fd()
            };
            #[cfg(windows)]
            let raw_fd = {
                use std::os::windows::io::IntoRawHandle as _;
                unsafe extern "C" {
                    /// Associates a UCRT descriptor with a Win32 OS `HANDLE`.
                    ///
                    /// # Arguments
                    ///
                    /// * `osfhandle` - Raw Win32 handle.
                    /// * `flags` - UCRT open flags (`0`).
                    fn _open_osfhandle(osfhandle: isize, flags: i32) -> i32;
                }
                let dup_f = f.try_clone().unwrap_or_else(|_| std::process::abort());
                // SAFETY: `dup_f.into_raw_handle()` transfers exclusive ownership of a duplicated handle sharing the kernel `FILE_OBJECT` offset with `f`.
                unsafe { _open_osfhandle(dup_f.into_raw_handle() as isize, 0) }
            };
            arm_x91_bad_char_fstat((&raw mut st_buf) as usize, raw_fd, 0);
            // SAFETY: Valid non-null `other_buf` pointer and zeroed slice lengths.
            let rc_other = unsafe {
                coblang_rt_check_based(
                    (&raw const other_buf).cast::<u8>(),
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                    core::ptr::null(),
                    0,
                )
            };
            assert_eq!(rc_other, 0);
            // SAFETY: Valid 2-byte `st_buf` pointer and zeroed slice lengths.
            let rc_before = unsafe {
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
            assert_eq!(rc_before, 0);
            assert_eq!(&st_buf, b"00");
            let mut one = [0_u8; 1];
            let _ignored = f.read(&mut one);
            // SAFETY: Valid 2-byte `st_buf` pointer after advancing `f` past offset `0`.
            let rc_after = unsafe {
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
            assert_eq!(rc_after, 0);
            assert_eq!(&st_buf, b"71");
            #[cfg(windows)]
            if raw_fd >= 0 {
                unsafe extern "C" {
                    /// Closes open UCRT descriptor `fd`.
                    ///
                    /// # Arguments
                    ///
                    /// * `fd` - Descriptor to close.
                    fn _close(fd: i32) -> i32;
                }
                // SAFETY: `raw_fd` owns the duplicated `HANDLE` transferred to `_open_osfhandle` above.
                unsafe {
                    let _ignored = _close(raw_fd);
                }
            }
        }
    }
    let _ignored = fs::remove_file(&tmp_path);

    st_buf = *b"00";
    arm_x91_bad_char_fstat((&raw mut st_buf) as usize, -1, 0);
    // SAFETY: Valid 2-byte `st_buf`.
    let _ignored = unsafe {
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
}

/// Exercises `COB_SIGNAL_REGIME` `raise(SIGSEGV)` inside an isolated single-threaded child process.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_based_signal_regime_child_branch() {
    let _serial = serial_lock();
    assert_eq!(run_isolated_worker("sig_regime"), 0);
}

/// Exercises `coblang_rt_resolve_entry` and `coblang_rt_resolve_external` `errno` and size-mismatch paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `coblang_rt_resolve_entry` / `external` in integration test."
)]
fn resolve_entry_and_external_size_mismatch_branches() {
    let _serial = serial_lock();
    // SAFETY: Valid whitespace-only name slice.
    assert!(unsafe { coblang_rt_resolve_entry(b"   ".as_ptr(), 3) }.is_null());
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
    assert_eq!(p_errno, hosted_cobol_errno_ptr());

    let init = *b"12345678";
    // SAFETY: Valid name and 8-byte initializer.
    let p1 =
        unsafe { coblang_rt_resolve_external(b"M11_EXT_SZ\t".as_ptr(), 11, 8, init.as_ptr(), 8) };
    assert!(!p1.is_null());
    // SAFETY: Valid name slice.
    let p_small = unsafe {
        coblang_rt_resolve_external(b"M11_EXT_SZ\ta.cob:9".as_ptr(), 18, 4, core::ptr::null(), 0)
    };
    assert_eq!(p_small, p1);
    // SAFETY: Single-threaded under `serial_lock`.
    unsafe {
        std::env::set_var("COB_DISABLE_WARNINGS", "1");
    }
    // SAFETY: Valid name slice with warnings suppressed.
    let p_small_quiet =
        unsafe { coblang_rt_resolve_external(b"M11_EXT_SZ".as_ptr(), 10, 4, core::ptr::null(), 0) };
    assert_eq!(p_small_quiet, p1);
    // SAFETY: Single-threaded under `serial_lock`.
    unsafe {
        std::env::remove_var("COB_DISABLE_WARNINGS");
    }
    with_c_abi_state(|st| {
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
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = true;
    });
    assert_eq!(run_isolated_worker("ext_fatal"), 1);
}

/// Exercises `read_signed_int_sized`, `write_signed_int_sized`, `CBL_GC_HOSTED`, and `CBL_OC_HOSTED`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI `CBL_GC_HOSTED` and sized integer helpers."
)]
fn hosted_and_sized_integer_codec_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(CAbiRuntimeState::reset);
    let mut buf = [0_u8; 8];
    // SAFETY: `buf` holds 8 writable/readable bytes across all tested widths.
    unsafe {
        assert_eq!(read_signed_int_sized(core::ptr::null(), 4, false), 0);
        write_signed_int_sized(core::ptr::null_mut(), 4, false, 9);
        write_signed_int_sized(buf.as_mut_ptr(), 0, false, 12);
        assert_eq!(read_signed_int_sized(buf.as_ptr(), 0, false), 12);
        write_signed_int_sized(buf.as_mut_ptr(), 1, false, 7);
        assert_eq!(read_signed_int_sized(buf.as_ptr(), 1, false), 7);
        if let Some(b0) = buf.first_mut() {
            *b0 = b'5';
        }
        assert_eq!(read_signed_int_sized(buf.as_ptr(), 1, false), 5);
        for &(w, be, val) in &[
            (2_usize, true, -123_i64),
            (2, false, 321),
            (4, true, -9999),
            (4, false, 8888),
            (8, true, -123_456),
            (8, false, 654_321),
            (3, false, 42),
        ] {
            write_signed_int_sized(buf.as_mut_ptr(), w, be, val);
            assert_eq!(i64::from(read_signed_int_sized(buf.as_ptr(), w, be)), val);
        }

        assert_eq!(CBL_GC_HOSTED(core::ptr::null_mut(), c"stdin".as_ptr()), 1);
        assert_eq!(
            CBL_GC_HOSTED(buf.as_mut_ptr().cast::<c_char>(), core::ptr::null()),
            1
        );
        for key in [
            c"stdin",
            c"stdout",
            c"stderr",
            c"errno",
            c"argc",
            c"argv",
            c"cell",
            c"tzname",
            c"timezone",
            c"daylight",
        ] {
            assert_eq!(
                CBL_OC_HOSTED(buf.as_mut_ptr().cast::<c_char>(), key.as_ptr()),
                0
            );
        }
        assert_eq!(
            CBL_GC_HOSTED(buf.as_mut_ptr().cast::<c_char>(), c"unknown_res".as_ptr()),
            1
        );
        with_c_abi_state(|st| {
            st.set_c_host_active();
            st.c_host_argc = 3;
            st.c_host_argv = buf.as_ptr() as usize;
        });
        assert_eq!(
            hosted_with_sizes(buf.as_mut_ptr(), 4, false, b"argc".as_ptr(), 4),
            0
        );
        assert_eq!(
            hosted_with_sizes(buf.as_mut_ptr(), 8, false, b"argv".as_ptr(), 4),
            0
        );
        with_c_abi_state(CAbiRuntimeState::reset);
    }
}

/// Exercises `dispatch_builtin_from_call_invoke`, `CBL_GC_FORK`, and `CBL_GC_WAITPID`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `dispatch_builtin_from_call_invoke` and `CBL_GC_FORK`."
)]
fn invoke_scalar_and_fork_waitpid_coverage() {
    let _serial = serial_lock();
    let mut text = *b"abCD";
    let len_slot = 4_i32.to_ne_bytes();
    let c_words = [text.as_mut_ptr() as usize, 0];
    let f_ptrs = [text.as_mut_ptr() as usize, len_slot.as_ptr() as usize];
    let sizes = [4_usize, 4];
    let be = [0_u8, 0];
    let ck = [0_u8, 0];
    // SAFETY: Validated `text` and `len_slot` slices.
    let rc = unsafe {
        dispatch_builtin_from_call_invoke("CBL_TOUPPER", &c_words, &f_ptrs, &sizes, &be, &ck)
    };
    assert_eq!(rc, Some(0));
    assert_eq!(&text, b"ABCD");

    let mut dst = *b"\x0F\xF0";
    let src = *b"\xF0\x0F";
    let len2 = 2_i32.to_ne_bytes();
    // SAFETY: Validated 2-byte `src`/`dst` and 4-byte `len2`.
    let rc_or = unsafe {
        dispatch_builtin_from_call_invoke(
            "CBL_OR",
            &[src.as_ptr() as usize, dst.as_mut_ptr() as usize, 2],
            &[
                src.as_ptr() as usize,
                dst.as_mut_ptr() as usize,
                len2.as_ptr() as usize,
            ],
            &[2, 2, 4],
            &[0, 0, 0],
            &[0, 0, 2],
        )
    };
    assert_eq!(rc_or, Some(0));
    assert_eq!(&dst, b"\xFF\xFF");

    let mut mem_p: *mut u8 = core::ptr::null_mut();
    // SAFETY: Validated `mem_p` out-slot.
    let rc_alloc = unsafe {
        dispatch_builtin_from_call_invoke(
            "CBL_ALLOC_MEM",
            &[(&raw mut mem_p) as usize, 16, 0],
            &[(&raw mut mem_p) as usize, 0, 0],
            &[8, 4, 4],
            &[0, 0, 0],
            &[0, 2, 2],
        )
    };
    assert_eq!(rc_alloc, Some(0));
    // SAFETY: Validated allocated `mem_p`.
    let rc_free = unsafe { CBL_FREE_MEM(mem_p) };
    assert_eq!(rc_free, 0);
    // SAFETY: Validated `CBL_GC_SET_SCR_SIZE` scalar dispatch.
    let scr_opt = unsafe {
        dispatch_builtin_from_call_invoke(
            "CBL_GC_SET_SCR_SIZE",
            &[24, 80],
            &[0, 0],
            &[4, 4],
            &[0, 0],
            &[2, 2],
        )
    };
    assert!(scr_opt.is_some());

    // SAFETY: Null guard on `CBL_GC_WAITPID`.
    let rc_null_wait = unsafe { CBL_GC_WAITPID(core::ptr::null()) };
    assert_eq!(rc_null_wait, -1);
    assert_eq!(run_isolated_worker("cbl_fork"), 0);
}

/// Exercises `getopt_with_meta` across short options, long options, ambiguity, truncation, and errors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `getopt_with_meta` with stack buffers."
)]
fn getopt_short_and_long_coverage() {
    let _serial = serial_lock();
    with_global_runtime(|rt| {
        rt.initialize(vec![
            String::from("prog"),
            String::from("pos"),
            String::from("-ab"),
            String::from("-j5"),
            String::from("-k"),
            String::from("--alpha=longval"),
            String::from("--amb"),
            String::from("--unknown"),
            String::from("--"),
            String::from("-a"),
        ]);
    });
    let mut valpoint = *b"    ";
    let mut long_tbl = Vec::new();
    long_tbl.extend_from_slice(&make_longopt_record(
        b"alpha",
        b'1',
        (&raw mut valpoint) as usize,
        *b"ALPH",
    ));
    long_tbl.extend_from_slice(&make_longopt_record(b"ambig1", b'0', 0, *b"A1  "));
    long_tbl.extend_from_slice(&make_longopt_record(b"ambig2", b'2', 0, *b"A2  "));
    long_tbl.extend_from_slice(&make_longopt_record(b"", b'0', 0, *b"    "));

    let so = b":abj:k::\0";
    let mut li = [0_u8; 4];
    let mut rc_ch = [b' '; 4];
    let mut ov = [b' '; 4];
    let args = [
        so.as_ptr() as usize,
        long_tbl.as_ptr() as usize,
        li.as_mut_ptr() as usize,
        0,
        rc_ch.as_mut_ptr() as usize,
        ov.as_mut_ptr() as usize,
    ];
    let sizes = [8_usize, long_tbl.len(), 4, 0, 4, 4];
    let be = [0_u8; 6];
    // SAFETY: Validated stack option buffers.
    unsafe {
        assert_eq!(getopt_with_meta(&[0; 3], &[], &[]), -1);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'a'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'b'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'j'));
        assert_eq!(&ov, b"5   ");
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'k'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(&valpoint, b"ALPH");
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'?'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'?'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), -1);

        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        assert_eq!(getopt_with_meta(&args, &[8, 37, 4, 0, 4, 4], &be), -1);
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
    }
}

/// Exercises `CBL_EXIT_PROC`, `CBL_ERROR_PROC`, and `X"91"` (`46`..`49` and `69` error paths).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_EXIT_PROC`, `CBL_ERROR_PROC`, and `dispatch_x91_builtin`."
)]
fn exit_error_proc_and_x91_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(CAbiRuntimeState::reset);
    let mut param = [0_u8; 9];
    let fn_addr = (dummy_proc_cb as *const ()).expose_provenance();
    if let Some(p_head) = param.get_mut(..8) {
        p_head.copy_from_slice(&fn_addr.to_ne_bytes());
    }
    if let Some(p_prio) = param.get_mut(8) {
        *p_prio = 50;
    }

    // SAFETY: Validated `flag` and 9-byte `param` buffers.
    unsafe {
        assert_eq!(
            CBL_EXIT_PROC(core::ptr::null(), param.as_mut_ptr().cast()),
            -1
        );
        assert_eq!(CBL_EXIT_PROC(&0, param.as_mut_ptr().cast()), 0);
        assert_eq!(CBL_EXIT_PROC(&0, param.as_mut_ptr().cast()), -1);
        assert_eq!(CBL_EXIT_PROC(&2, param.as_mut_ptr().cast()), 0);
        assert_eq!(param.get(8).copied(), Some(64));
        if let Some(p_prio) = param.get_mut(8) {
            *p_prio = 30;
        }
        assert_eq!(CBL_EXIT_PROC(&3, param.as_mut_ptr().cast()), 0);
        assert_eq!(CBL_EXIT_PROC(&1, param.as_mut_ptr().cast()), 0);
        assert_eq!(CBL_EXIT_PROC(&1, param.as_mut_ptr().cast()), -1);
        assert_eq!(CBL_EXIT_PROC(&9, param.as_mut_ptr().cast()), -1);

        assert_eq!(CBL_ERROR_PROC(core::ptr::null(), param.as_ptr().cast()), -1);
        assert_eq!(CBL_ERROR_PROC(&0, param.as_ptr().cast()), 0);
        assert_eq!(CBL_ERROR_PROC(&1, param.as_ptr().cast()), 0);
        assert_eq!(CBL_ERROR_PROC(&1, param.as_ptr().cast()), -1);
        assert_eq!(CBL_ERROR_PROC(&9, param.as_ptr().cast()), -1);
    }

    assert!(is_x91_target_name("__COBLANG_X91__"));
    assert!(is_x91_target_name("\u{0091}"));
    assert!(!is_x91_target_name("CBL_OR"));
    assert!(has_unescaped_ls_nulls_control_byte(b"AB\x01CD"));
    assert!(!has_unescaped_ls_nulls_control_byte(
        b"AB\x00\x01CD
"
    ));

    let mut res_byte = 0_u8;
    let fun46 = 46_u8;
    let fun99 = 99_u8;
    let bad_bridge = CobX91FileBridge {
        magic: 0,
        is_line_sequential: 1,
        spec_ptr: core::ptr::null(),
        spec_len: 0,
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: core::ptr::null_mut(),
    };
    let ok_bridge = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: core::ptr::null(),
        spec_len: 0,
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: core::ptr::null_mut(),
    };
    // SAFETY: Validated stack `res_byte`, `fun*`, and `CobX91FileBridge` structs.
    unsafe {
        let _ignored = dispatch_x91_builtin(&[(&raw mut res_byte) as usize, 0, 0], &[1, 1, 0], &[]);
        assert_eq!(res_byte, 69);
        let _ignored = dispatch_x91_builtin(
            &[(&raw mut res_byte) as usize, (&raw const fun99) as usize, 0],
            &[1, 1, 0],
            &[],
        );
        assert_eq!(res_byte, 69);
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut res_byte) as usize,
                (&raw const fun46) as usize,
                (&raw const bad_bridge) as usize,
            ],
            &[1, 1, size_of::<CobX91FileBridge>()],
            &[],
        );
        assert_eq!(res_byte, 69);
        for fcode in [46_u8, 47, 48, 49] {
            let _ignored = dispatch_x91_builtin(
                &[
                    (&raw mut res_byte) as usize,
                    (&raw const fcode) as usize,
                    (&raw const ok_bridge) as usize,
                ],
                &[1, 1, size_of::<CobX91FileBridge>()],
                &[],
            );
            assert_eq!(res_byte, 0);
        }
    }
}

/// Exercises `SYSTEM` `$PATH` expansion, `decode_sleep_u64` BCD/BE/LE arms, and `hosted_with_sizes`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI builtin dispatchers and stack parameter buffers."
)]
fn additional_10g_dispatch_sleep_and_hosted_branches() {
    let _serial = serial_lock();
    assert_eq!(dummy_proc_cb(), 0);
    assert_eq!(decode_sleep_u64(&[], false, 4), 0);
    assert_eq!(decode_sleep_u64(&[0x00, 0x12, 0x3C], false, 4), 123);
    assert_eq!(decode_sleep_u64(&[0x01, 0x2D], false, 4), 0);
    assert_eq!(decode_sleep_u64(&[0xFA, 0x0C], false, 4), 0);
    assert_eq!(decode_sleep_u64(&[1, 2], false, 4), 0);
    assert_eq!(decode_sleep_u64(&12_i64.to_be_bytes(), true, 8), 12);
    assert_eq!(
        decode_sleep_u64(&12_i64.to_ne_bytes(), cfg!(target_endian = "big"), 8),
        12
    );
    assert_eq!(decode_sleep_u64(&12_i32.to_be_bytes(), true, 4), 12);
    assert_eq!(
        decode_sleep_u64(&12_i32.to_ne_bytes(), cfg!(target_endian = "big"), 4),
        12
    );
    assert_eq!(decode_sleep_u64(&[1, 2, 3], false, 2), 0);

    let saved_path = std::env::var_os("PATH");
    // SAFETY: Serialized under `serial_lock`.
    unsafe {
        std::env::set_var("PATH", "$PATH:/usr/bin:/bin");
        let _ignored = SYSTEM(c"true".as_ptr().cast::<u8>());
        if let Some(p) = saved_path {
            std::env::set_var("PATH", p);
        }
        assert_eq!(nanosleep_with_meta(core::ptr::null(), 0, false), -1);
        let zero8 = 0_i64.to_ne_bytes();
        assert_eq!(nanosleep_with_meta(zero8.as_ptr(), 0, false), 0);
        assert_eq!(nanosleep_with_meta(zero8.as_ptr(), 8, true), 0);
        assert_eq!(sleep_with_meta(core::ptr::null(), 0, false), -1);
        assert_eq!(sleep_with_meta(zero8.as_ptr(), 0, false), 0);

        for be_mode in [true, false] {
            HOSTED_ERRNO_BIG_ENDIAN.store(be_mode, std::sync::atomic::Ordering::SeqCst);
            sync_hosted_errno_after_c_call();
            sync_hosted_errno_before_c_call();
        }
        assert!(!coblang_rt::cob_lifecycle_abi::binary_by_val_uses_be_tail(
            0, false
        ));
        assert!(coblang_rt::cob_lifecycle_abi::binary_by_val_uses_be_tail(
            0, true
        ));
        assert!(coblang_rt::cob_lifecycle_abi::binary_by_val_uses_be_tail(
            1, false
        ));
        assert_eq!(
            coblang_rt::cob_lifecycle_abi::effective_builtin_be_flag(1, 0x12, false),
            1
        );
        assert_eq!(
            coblang_rt::cob_lifecycle_abi::effective_builtin_be_flag(0, 0x11, true),
            1
        );
        assert_eq!(
            coblang_rt::cob_lifecycle_abi::effective_builtin_be_flag(0, 0x12, true),
            0
        );
        assert_eq!(
            coblang_rt::cob_lifecycle_abi::effective_builtin_be_flag(0, 0x11, false),
            0
        );
        let mut big_endian_handle4 = [0_u8; 4];
        let mut little_endian_handle8 = [0_u8; 8];
        coblang_rt::xml_json_oo_abi::encode_native_oo_handle(&mut big_endian_handle4, 0x1234, true);
        assert_eq!(big_endian_handle4, [0, 0, 0x12, 0x34]);
        coblang_rt::xml_json_oo_abi::encode_native_oo_handle(
            &mut little_endian_handle8,
            0x1234,
            false,
        );
        assert_eq!(little_endian_handle8, [0x34, 0x12, 0, 0, 0, 0, 0, 0]);

        with_c_abi_state(CAbiRuntimeState::reset);
        with_global_runtime(|rt| rt.initialize(vec![String::from("p0"), String::from("a1")]));
        let mut slot8 = [0_u8; 8];
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, true, core::ptr::null(), 0),
            1
        );
        for (k, sz, be) in [
            (b"errno".as_slice(), 8_usize, true),
            (b"argc".as_slice(), 4, true),
            (b"argv".as_slice(), 8, false),
            (b"cell".as_slice(), 4, false),
            (b"stdin".as_slice(), 8, false),
            (b"tzname".as_slice(), 8, false),
            (b"timezone".as_slice(), 8, true),
            (b"daylight".as_slice(), 4, true),
        ] {
            assert_eq!(
                hosted_with_sizes(slot8.as_mut_ptr(), sz, be, k.as_ptr(), k.len()),
                0
            );
        }
    }
}

/// Exercises `exit_proc_with_sizes` and `error_proc_with_sizes` null, zero-address, and duplicate-registration branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `exit_proc_with_sizes` and `error_proc_with_sizes` pointer guards."
)]
fn verify_exit_and_error_proc_with_sizes_branches() {
    let zero_ptr_buf = [0_u8; 9];
    let mut p8 = (dummy_proc_cb as *const ())
        .expose_provenance()
        .to_ne_bytes();
    // SAFETY: Caller holds `serial_lock` and stack buffers match the declared sizes.
    unsafe {
        assert_eq!(
            exit_proc_with_sizes(&0, 0, false, core::ptr::null_mut(), 9),
            -1
        );
        assert_eq!(
            exit_proc_with_sizes(&0, 0, false, zero_ptr_buf.as_ptr().cast_mut(), 9),
            -1
        );
        with_c_abi_state(|st| st.exit_procs.clear());
        assert_eq!(exit_proc_with_sizes(&2, 1, false, p8.as_mut_ptr(), 8), -1);
        assert_eq!(exit_proc_with_sizes(&3, 1, false, p8.as_mut_ptr(), 8), 0);
        assert_eq!(exit_proc_with_sizes(&2, 1, false, p8.as_mut_ptr(), 8), 0);
        assert_eq!(
            error_proc_with_sizes(&0, 0, false, core::ptr::null(), 8),
            -1
        );
        assert_eq!(
            error_proc_with_sizes(&0, 0, false, zero_ptr_buf.as_ptr(), 8),
            -1
        );
        with_c_abi_state(|st| st.error_procs.clear());
        assert_eq!(error_proc_with_sizes(&0, 1, false, p8.as_ptr(), 8), 0);
        assert_eq!(error_proc_with_sizes(&0, 1, false, p8.as_ptr(), 8), 0);
    }
}

/// Exercises `dispatch_builtin_from_call_invoke`, `try_dispatch_builtin_with_meta`, and `exit`/`error` proc branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI builtin dispatchers and stack parameter buffers."
)]
fn additional_10g_meta_dispatch_and_proc_branches() {
    let _serial = serial_lock();
    let zero8 = 0_i64.to_ne_bytes();
    let mut slot8 = [0_u8; 8];
    // SAFETY: Serialized under `serial_lock` with valid stack buffers.
    unsafe {
        assert_eq!(
            resolve_invoke_scalar_arg(&[9], &[0], &[4], &[0], &[0], 0),
            0
        );
        let _ignored = dispatch_builtin_from_call_invoke(
            "CBL_GET_PROGRAM_INFO",
            &[99],
            &[0, 0, 0, 0],
            &[4, 0, 0, 0],
            &[0; 4],
            &[2, 0, 0, 0],
        );
        for short_fn in [
            "CBL_TOUPPER",
            "CBL_OR",
            "CBL_ALLOC_MEM",
            "CBL_GC_SET_SCR_SIZE",
            "NO_SUCH",
        ] {
            let _ignored = dispatch_builtin_from_call_invoke(short_fn, &[], &[], &[], &[], &[]);
        }

        let _ignored = try_dispatch_builtin_with_meta(
            "CBL_GET_PROGRAM_INFO",
            &[99, 0, 0, 0],
            &[4; 4],
            &[0; 4],
        );
        let mut r91 = 0_u8;
        let f99 = 99_i32.to_be_bytes();
        let _ignored = try_dispatch_builtin_with_meta(
            "__COBLANG_X91__",
            &[0, f99.as_ptr() as usize, 0],
            &[0, 4, 0],
            &[0, 1, 0],
        );
        let _ignored = try_dispatch_builtin_with_meta(
            "\u{0091}",
            &[(&raw mut r91) as usize, f99.as_ptr() as usize, 0],
            &[1, 4, 0],
            &[0, 1, 0],
        );
        let neg_pid = (-1_i32).to_ne_bytes();
        assert_eq!(
            try_dispatch_builtin_with_meta("CBL_GC_WAITPID", &[0], &[0], &[0]),
            Some(-1)
        );
        assert_eq!(
            try_dispatch_builtin_with_meta(
                "CBL_GC_WAITPID",
                &[neg_pid.as_ptr() as usize],
                &[4],
                &[0],
            ),
            Some(-1)
        );
        assert_eq!(
            try_dispatch_builtin_with_meta(
                "CBL_OC_NANOSLEEP",
                &[zero8.as_ptr() as usize],
                &[8],
                &[0],
            ),
            Some(0)
        );
        let _ignored = try_dispatch_builtin_with_meta(
            "CBL_GC_HOSTED",
            &[slot8.as_mut_ptr() as usize, b"argc".as_ptr() as usize],
            &[4, 4],
            &[0, 0],
        );
        let _ignored = try_dispatch_builtin_with_meta("CBL_GC_GETOPT", &[0; 6], &[0; 6], &[0; 6]);
        let _ignored = try_dispatch_builtin_with_meta("CBL_EXIT_PROC", &[0, 0], &[1, 8], &[0, 0]);
        let _ignored = try_dispatch_builtin_with_meta("CBL_ERROR_PROC", &[0, 0], &[1, 8], &[0, 0]);
    }
    verify_exit_and_error_proc_with_sizes_branches();
}

/// Exercises remaining `CBL_GC_GETOPT` (`long_only`, prefix match, missing/next-arg, truncation) branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_GC_GETOPT` C-ABI symbol and stack option buffers."
)]
fn additional_10g_getopt_branches() {
    let _serial = serial_lock();
    with_global_runtime(|rt| rt.initialize(Vec::new()));
    // SAFETY: Null pointers handled cleanly by `CBL_GC_GETOPT`.
    let rc_empty = unsafe {
        CBL_GC_GETOPT(
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    };
    assert_eq!(rc_empty, -1);

    with_global_runtime(|rt| {
        rt.initialize(vec![
            String::from("/bin/myprog"),
            String::from("-"),
            String::from("-uni"),
            String::from("--req"),
            String::from("longvalue"),
            String::from("--opt=12345"),
            String::from("-za"),
            String::from("-r"),
            String::from("shortlong"),
            String::from("-r"),
        ]);
    });
    let mut long_tbl = Vec::new();
    long_tbl.extend_from_slice(&make_longopt_record(b"uniq\0", 0, 0, *b"U   "));
    long_tbl.extend_from_slice(&make_longopt_record(b"req", 1, 0, *b"R   "));
    long_tbl.extend_from_slice(&make_longopt_record(b"opt", 2, 0, *b"O   "));
    let lo_flag = 1_i32.to_ne_bytes();
    let so_no_colon = b"ar:\0";
    let mut ov2 = [b' '; 2];
    let args = [
        so_no_colon.as_ptr() as usize,
        long_tbl.as_ptr() as usize,
        0,
        lo_flag.as_ptr() as usize,
        0,
        ov2.as_mut_ptr() as usize,
    ];
    let sizes = [3_usize, long_tbl.len(), 0, 4, 0, 2];
    let be = [0_u8; 6];
    // SAFETY: Validated stack buffers.
    unsafe {
        assert!(parse_getopt_long_table(core::ptr::null(), 0).is_empty());
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'U'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'?'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'a'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'?'));
    }
    with_global_runtime(|rt| {
        rt.initialize(vec![
            String::from("p"),
            String::from("-a"),
            String::from("-r"),
        ]);
    });
    let so_colon = b":ar:\0";
    let args_c = [
        so_colon.as_ptr() as usize,
        long_tbl.as_ptr() as usize,
        0,
        1,
        0,
        0,
    ];
    // SAFETY: Validated stack buffers.
    unsafe {
        assert_eq!(
            getopt_with_meta(&args_c, &[4, long_tbl.len(), 0, 0, 0, 0], &be),
            i32::from(b'a')
        );
        assert_eq!(
            getopt_with_meta(&args_c, &[4, long_tbl.len(), 0, 0, 0, 0], &be),
            i32::from(b':')
        );
    }
    with_global_runtime(|rt| {
        rt.initialize(vec![String::from("p"), String::from("--req")]);
    });
    // SAFETY: Validated stack buffers.
    unsafe {
        assert_eq!(
            getopt_with_meta(&args_c, &[4, long_tbl.len(), 0, 0, 0, 0], &be),
            i32::from(b'?')
        );
    }
}

/// Encodes a `LINE SEQUENTIAL` `FileConnectorWireSpec` for Track 10G `X'91'` bridge tests.
///
/// # Arguments
///
/// * `owner_unit` - Test `u32` owner unit argument.
/// * `fc_id` - Test `u32` fc id argument.
/// * `prefix` - Test `&str` prefix argument.
/// * `assign` - Test `WireAssignKind` assign argument.
fn make_x91_ls_spec(owner_unit: u32, fc_id: u32, prefix: &str, assign: WireAssignKind) -> Vec<u8> {
    encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit,
            owner_fc: fc_id,
        },
        file_name: format!("{prefix}{fc_id}"),
        organization: HirFileOrganization::LineSequential,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign,
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 18,
        max_record_bytes: 18,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Automatic,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    })
}

/// Exercises `dispatch_x91_builtin` functions `48` and `49` across live `OPEN`/`WRITE` cycles.
#[expect(
    unsafe_code,
    reason = "Exercises live X91 file bridge reopen and fileio_abi calls."
)]
/// Helper `run_live_x91_write_cycles`.
///
/// # Arguments
///
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `combined` - Test `&[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()]` combined argument.
/// * `rec_data` - Test `&[u8; 18]` rec data argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
fn run_live_x91_write_cycles(
    lit_spec: &[u8],
    combined: &[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()],
    rec_data: &[u8; 18],
    fstat: &mut [u8; 2],
) {
    let f48 = 48_u8;
    let f49 = 49_u8;
    let mut rbyte = 0_u8;
    // SAFETY: Validated `lit_spec`, `combined`, `rec_data`, and `fstat` stack slices.
    unsafe {
        for round in [0_u8, 1] {
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
                lit_spec.as_ptr(),
                lit_spec.len(),
                core::ptr::null(),
                0,
                1,
                0,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
            let _ignored = dispatch_x91_builtin(
                &[
                    (&raw mut rbyte) as usize,
                    (&raw const f48) as usize,
                    combined.as_ptr() as usize,
                ],
                &[1, 1, combined.len()],
                &[],
            );
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_write(
                lit_spec.as_ptr(),
                lit_spec.len(),
                rec_data.as_ptr(),
                18,
                0,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
            if round == 0 {
                let _ignored = dispatch_x91_builtin(
                    &[
                        (&raw mut rbyte) as usize,
                        (&raw const f49) as usize,
                        combined.as_ptr() as usize,
                    ],
                    &[1, 1, combined.len()],
                    &[],
                );
            }
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
                lit_spec.as_ptr(),
                lit_spec.len(),
                0,
                fstat.as_mut_ptr(),
                0,
            );
        }
    }
}

/// Exercises `dispatch_x91_builtin` functions `46` and `49` across live `OPEN INPUT`/`READ` cycles.
#[expect(
    unsafe_code,
    reason = "Exercises live X91 file bridge reopen and fileio_abi calls."
)]
/// Helper `run_live_x91_open_write_read_cycles`.
///
/// # Arguments
///
/// * `tmp_p` - Test `&std::path::Path` tmp p argument.
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `combined` - Test `&[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()]` combined argument.
/// * `rec_data` - Test `&mut [u8; 18]` rec data argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
fn run_live_x91_open_write_read_cycles(
    tmp_p: &std::path::Path,
    lit_spec: &[u8],
    combined: &[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()],
    rec_data: &mut [u8; 18],
    fstat: &mut [u8; 2],
) {
    run_live_x91_write_cycles(lit_spec, combined, rec_data, fstat);
    let f46 = 46_u8;
    let f49 = 49_u8;
    let mut rbyte = 0_u8;
    // SAFETY: Validated `lit_spec`, `combined`, `rec_data`, and `fstat` stack slices.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f49) as usize,
                combined.as_ptr() as usize,
            ],
            &[1, 1, combined.len()],
            &[],
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            lit_spec.as_ptr(),
            lit_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = fs::write(tmp_p, b"\x1F\n\x1E\n");
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_read(
            lit_spec.as_ptr(),
            lit_spec.len(),
            rec_data.as_mut_ptr(),
            18,
            0,
            0,
            core::ptr::null(),
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f46) as usize,
                combined.as_ptr() as usize,
            ],
            &[1, 1, combined.len()],
            &[],
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            lit_spec.as_ptr(),
            lit_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Exercises live `X'91'` `LINE SEQUENTIAL` connector refresh and `COB_LS_INSTAB` / `COB_LS_NULLS` helpers.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises live X91 file bridge reopen and fileio_abi calls."
)]
fn additional_10g_live_x91_branches() {
    let _serial = serial_lock();
    let (buggy_tab, exact_tab) = encode_instab_preserving_tabs(b"A\tB     C       Z ");
    assert_ne!(buggy_tab, exact_tab);
    assert!(!has_unescaped_ls_nulls_control_byte(b"PLAIN\r\n\x01"));
    assert!(!has_unescaped_ls_nulls_control_byte(b"\x00"));

    let tmp_p = std::env::temp_dir().join("coblang_x91_live_10g.dat");
    let tmp_s = tmp_p.to_string_lossy().into_owned();
    let lit_spec = make_x91_ls_spec(99, 1, "FX", WireAssignKind::Literal(tmp_s.clone()));
    let dyn_spec = make_x91_ls_spec(99, 2, "FX", WireAssignKind::DynamicBuffer);
    let env_spec = make_x91_ls_spec(99, 3, "FX", WireAssignKind::EnvOrLiteral(tmp_s.clone()));
    let dev_spec = make_x91_ls_spec(99, 4, "FX", WireAssignKind::DisplayDevice);
    let mut fstat = *b"00";
    let mut rec_data = *b"A\tB     C         ";
    let rec_attr = CobFieldAttr::default_alphanumeric();
    let mut rec_fld = CobField {
        size: rec_data.len(),
        data: rec_data.as_mut_ptr(),
        attr: &raw const rec_attr,
    };
    let mut combined = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let cf_val = CobFile {
        select_name: core::ptr::null(),
        file_status: fstat.as_mut_ptr(),
        assign: core::ptr::null_mut(),
        record: &raw mut rec_fld,
        variable_record: core::ptr::null_mut(),
        record_min: 18,
        record_max: 18,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    let br_lit = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: lit_spec.as_ptr(),
        spec_len: lit_spec.len(),
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: fstat.as_mut_ptr(),
    };
    let f46 = 46_u8;
    // SAFETY: Writes `CobFile + CobX91FileBridge` into `combined` and exercises `dispatch_x91_builtin`.
    unsafe {
        core::ptr::write_unaligned(combined.as_mut_ptr().cast::<CobFile>(), cf_val);
        core::ptr::write_unaligned(
            combined
                .as_mut_ptr()
                .add(size_of::<CobFile>())
                .cast::<CobX91FileBridge>(),
            br_lit,
        );
        let mut rbyte = 0_u8;
        let non_ls = CobX91FileBridge {
            is_line_sequential: 0,
            ..br_lit
        };
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f46) as usize,
                (&raw const non_ls) as usize,
            ],
            &[1, 1, size_of::<CobX91FileBridge>()],
            &[],
        );
        assert_eq!(rbyte, 69);
    }
    run_live_x91_open_write_read_cycles(&tmp_p, &lit_spec, &combined, &mut rec_data, &mut fstat);
    for br in [
        CobX91FileBridge {
            spec_ptr: b"bad".as_ptr(),
            spec_len: 3,
            ..br_lit
        },
        CobX91FileBridge {
            spec_ptr: dyn_spec.as_ptr(),
            spec_len: dyn_spec.len(),
            dyn_ptr: tmp_s.as_ptr(),
            dyn_len: tmp_s.len(),
            ..br_lit
        },
        CobX91FileBridge {
            spec_ptr: env_spec.as_ptr(),
            spec_len: env_spec.len(),
            ..br_lit
        },
        CobX91FileBridge {
            spec_ptr: dev_spec.as_ptr(),
            spec_len: dev_spec.len(),
            ..br_lit
        },
    ] {
        refresh_open_x91_line_seq_file(47, &br, None);
    }
    coblang_rt::fileio_abi::close_all_open_connectors();
    arm_x91_bad_char_fstat(0, -1, 0);
    let _ignored = fs::remove_file(&tmp_p);
}

/// Exercises `parse_getopt_long_table` and `getopt_with_meta` optional-arg, flag-pointer, and malformed-table branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `parse_getopt_long_table` and `getopt_with_meta` with stack option buffers."
)]
fn verify_remaining_10g_getopt_with_meta_branches() {
    // SAFETY: Caller holds `serial_lock` and stack buffers outlive all `getopt_with_meta` calls.
    unsafe {
        let dummy_tbl = [b' '; 10];
        assert!(parse_getopt_long_table(dummy_tbl.as_ptr(), 10).is_empty());

        let mut ov_unused = [b' '; 4];
        let mut vp = *b"    ";
        let mut long_tbl = Vec::new();
        long_tbl.extend_from_slice(&make_longopt_record(
            b"alpha",
            b'1',
            (&raw mut vp) as usize,
            *b"ALPH",
        ));
        let zero_lo = 0_i32.to_ne_bytes();
        let so = b":ak::\0";
        with_global_runtime(|rt| {
            rt.initialize(vec![
                String::from("p"),
                String::from("-kopt"),
                String::from("-:"),
                String::from("--alpha=hi"),
                String::from("-a"),
            ]);
        });
        let args = [
            so.as_ptr() as usize,
            long_tbl.as_ptr() as usize,
            0,
            zero_lo.as_ptr() as usize,
            0,
            ov_unused.as_mut_ptr() as usize,
        ];
        assert_eq!(
            getopt_with_meta(&args, &[5, long_tbl.len(), 0, 4, 0, 0], &[0; 6]),
            i32::from(b'k')
        );
        assert_eq!(
            getopt_with_meta(&args, &[5, long_tbl.len(), 0, 4, 0, 4], &[0; 6]),
            i32::from(b'?')
        );
        assert_eq!(
            getopt_with_meta(&args, &[5, long_tbl.len(), 0, 4, 0, 4], &[0; 6]),
            0
        );
        with_global_runtime(|rt| {
            rt.initialize(vec![String::from("p2"), String::from("-a")]);
        });
        let args_empty_lo = [so.as_ptr() as usize, long_tbl.as_ptr() as usize, 0, 1, 0, 0];
        assert_eq!(
            getopt_with_meta(&args_empty_lo, &[5, 0, 0, 4, 0, 0], &[0; 6]),
            i32::from(b'a')
        );

        let loc_ptr = core::ptr::with_exposed_provenance_mut::<u64>(
            c"gopt.cob:12".as_ptr().expose_provenance(),
        );
        let _ignored = coblang_rt::cob_lifecycle_abi::coblang_rt_get_call_param(
            (-4_i64).cast_unsigned(),
            loc_ptr,
        );
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        assert_eq!(getopt_with_meta(&args, &[5, 37, 0, 4, 0, 4], &[0; 6]), -1);
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
    }
}

/// Covers remaining `SYSTEM`, `sleep_with_meta`, `hosted_with_sizes`, and `getopt_with_meta` branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI builtins and stack option buffers."
)]
fn remaining_10g_builtins_edge_and_getopt_branches() {
    let _serial = serial_lock();
    assert_eq!(decode_sleep_u64(&[0xA1, 0x2C], false, 4), 0);
    assert_eq!(decode_sleep_u64(&[0x1A, 0x2C], false, 4), 0);
    assert!(is_x91_target_name("\u{FFFD}"));

    let saved_path = std::env::var_os("PATH");
    // SAFETY: Serialized under `serial_lock`.
    unsafe {
        std::env::remove_var("PATH");
        let _ignored = SYSTEM(c"exit 0".as_ptr().cast::<u8>());
        if let Some(p) = saved_path {
            std::env::set_var("PATH", p);
        }

        std::env::set_var("COBLANG_FAST_SLEEP", "1");
        let one4 = 0_i32.to_ne_bytes();
        assert_eq!(sleep_with_meta(one4.as_ptr(), 4, false), 0);
        std::env::remove_var("COBLANG_FAST_SLEEP");

        assert_eq!(
            resolve_invoke_scalar_arg(&[7], &[0], &[0], &[0], &[0], 0),
            7
        );
        let max_pid = i32::MAX.to_ne_bytes();
        assert_eq!(
            try_dispatch_builtin_with_meta(
                "CBL_GC_WAITPID",
                &[max_pid.as_ptr() as usize],
                &[4],
                &[0]
            ),
            Some(-1)
        );
        assert_eq!(
            try_dispatch_builtin_with_meta(
                "CBL_GC_WAITPID",
                &[max_pid.as_ptr() as usize],
                &[0],
                &[0]
            ),
            Some(-1)
        );

        let mut slot8 = [0_u8; 8];
        with_c_abi_state(|st| {
            st.reset();
            st.set_c_host_active();
            st.c_host_argv = 0;
        });
        with_global_runtime(|rt| rt.initialize(vec![String::from("p0")]));
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, false, b"argv".as_ptr(), 4),
            0
        );
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, false, b"argv".as_ptr(), 4),
            0
        );
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, false, b"   ".as_ptr(), 3),
            1
        );

        let mut param = [0_u8; 9];
        let fn_addr = (dummy_proc_cb as *const ()).expose_provenance();
        if let Some(h) = param.get_mut(..8) {
            h.copy_from_slice(&fn_addr.to_ne_bytes());
        }
        with_c_abi_state(|st| st.exit_procs.clear());
        assert_eq!(exit_proc_with_sizes(&0, 0, false, param.as_mut_ptr(), 0), 0);
    }
    verify_remaining_10g_getopt_with_meta_branches();
}

/// Exercises `dispatch_x91_builtin` null/magic/null-record guard branches for `X'91'`.
#[expect(
    unsafe_code,
    reason = "Exercises `dispatch_x91_builtin` null/magic/null-record guards."
)]
/// Helper `run_x91_bridge_guard_branches`.
///
/// # Arguments
///
/// * `br_empty` - Test `&CobX91FileBridge` br empty argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_x91_bridge_guard_branches(br_empty: &CobX91FileBridge, fstat: &mut [u8; 2]) {
    let f46 = 46_u8;
    let mut rbyte = 0_u8;
    let zero_combined = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    // SAFETY: Validated stack buffers.
    unsafe {
        let _ignored = dispatch_x91_builtin(
            &[(&raw mut rbyte) as usize, (&raw const f46) as usize, 0],
            &[1, 1, 0],
            &[],
        );
        assert_eq!(rbyte, 69);
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f46) as usize,
                zero_combined.as_ptr() as usize,
            ],
            &[1, 1, zero_combined.len()],
            &[],
        );
        assert_eq!(rbyte, 69);

        let mut null_rec_comb = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
        let mut null_data_fld = CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        };
        for rec_ptr in [core::ptr::null_mut(), &raw mut null_data_fld] {
            let cf0 = CobFile {
                select_name: core::ptr::null(),
                file_status: fstat.as_mut_ptr(),
                assign: core::ptr::null_mut(),
                record: rec_ptr,
                variable_record: core::ptr::null_mut(),
                record_min: 18,
                record_max: 18,
                fd: -1,
                organization: 1,
                access_mode: 1,
                lock_mode: 0,
                open_mode: 0,
                flag_optional: 0,
            };
            core::ptr::write_unaligned(null_rec_comb.as_mut_ptr().cast::<CobFile>(), cf0);
            core::ptr::write_unaligned(
                null_rec_comb
                    .as_mut_ptr()
                    .add(size_of::<CobFile>())
                    .cast::<CobX91FileBridge>(),
                *br_empty,
            );
            let _ignored = dispatch_x91_builtin(
                &[
                    (&raw mut rbyte) as usize,
                    (&raw const f46) as usize,
                    null_rec_comb.as_ptr() as usize,
                ],
                &[1, 1, null_rec_comb.len()],
                &[],
            );
        }
    }
}

/// Exercises `refresh_open_x91_line_seq_file` offset seek, status `71` arming, and dynamic assign reopen.
#[expect(
    unsafe_code,
    reason = "Exercises `refresh_open_x91_line_seq_file` seek and dynamic assign reopen."
)]
/// Helper `run_x91_seek_and_dyn_reopen_branches`.
///
/// # Arguments
///
/// * `tmp_p` - Test `&std::path::Path` tmp p argument.
/// * `tmp_s` - Test `&str` tmp s argument.
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `dyn_spec` - Test `&[u8]` dyn spec argument.
/// * `br_lit` - Test `&CobX91FileBridge` br lit argument.
/// * `br_empty` - Test `&CobX91FileBridge` br empty argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
fn run_x91_seek_and_dyn_reopen_branches(
    tmp_p: &std::path::Path,
    tmp_s: &str,
    lit_spec: &[u8],
    dyn_spec: &[u8],
    br_lit: &CobX91FileBridge,
    br_empty: &CobX91FileBridge,
    fstat: &mut [u8; 2],
) {
    let mut big = Vec::from(&b"\x1F\n\x1E\n"[..]);
    big.resize(20_000, b'A');
    big.push(b'\n');
    let _ignored = fs::write(tmp_p, &big);
    // SAFETY: Validated stack wire specs and `fstat` buffer.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        refresh_open_x91_line_seq_file(46, br_lit, None);
        refresh_open_x91_line_seq_file(
            46,
            &CobX91FileBridge {
                status_ptr: core::ptr::null_mut(),
                ..*br_lit
            },
            None,
        );
        let mut rbuf = [0_u8; 18];
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_read(
            lit_spec.as_ptr(),
            lit_spec.len(),
            rbuf.as_mut_ptr(),
            18,
            0,
            0,
            core::ptr::null(),
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        refresh_open_x91_line_seq_file(46, br_lit, None);
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            lit_spec.as_ptr(),
            lit_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );

        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            dyn_spec.as_ptr(),
            dyn_spec.len(),
            tmp_s.as_ptr(),
            tmp_s.len(),
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        refresh_open_x91_line_seq_file(
            47,
            &CobX91FileBridge {
                spec_ptr: dyn_spec.as_ptr(),
                spec_len: dyn_spec.len(),
                dyn_ptr: tmp_s.as_ptr(),
                dyn_len: tmp_s.len(),
                ..*br_empty
            },
            None,
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            dyn_spec.as_ptr(),
            dyn_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Opens `spec` with `mode` and default arguments for `X'91'` line-sequential bridge tests.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `mode` - Open mode code (`0` = input, `1` = output).
/// * `fstat` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_open` with valid local slice pointers."
)]
fn open_x91_test_file(spec: &[u8], mode: i32, fstat: &mut [u8; 2]) {
    // SAFETY: `spec` and `fstat` are valid slices for their lengths.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            spec.as_ptr(),
            spec.len(),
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
}

/// Closes `spec` with default options for `X'91'` line-sequential bridge tests.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `fstat` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_close` with valid local slice pointers."
)]
fn close_x91_test_file(spec: &[u8], fstat: &mut [u8; 2]) {
    // SAFETY: `spec` and `fstat` are valid slices for their lengths.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            spec.as_ptr(),
            spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Exercises `COB_LS_INSTAB` `48`/`49` tab-rewrite and mismatch branches on `lit_spec`.
///
/// # Arguments
///
/// * `tmp_p` - Test `&std::path::Path` tmp p argument.
/// * `tmp_s` - Test `&str` tmp s argument.
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `br_lit` - Test `&CobX91FileBridge` br lit argument.
/// * `br_empty` - Test `&CobX91FileBridge` br empty argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_x91_instab_rewrite_branches(
    tmp_p: &std::path::Path,
    tmp_s: &str,
    lit_spec: &[u8],
    br_lit: &CobX91FileBridge,
    br_empty: &CobX91FileBridge,
    fstat: &mut [u8; 2],
) {
    let tab_rec = b"A\tB     C         ";
    let (buggy_bytes, exact_bytes) = encode_instab_preserving_tabs(tab_rec);
    let _ignored = fs::write(tmp_p, b"PLAIN_NO_TAB\n");
    open_x91_test_file(lit_spec, 0, fstat);
    refresh_open_x91_line_seq_file(46, br_lit, None);
    close_x91_test_file(lit_spec, fstat);

    open_x91_test_file(lit_spec, 1, fstat);
    refresh_open_x91_line_seq_file(46, br_lit, None);
    refresh_open_x91_line_seq_file(47, br_lit, None);
    refresh_open_x91_line_seq_file(48, br_lit, None);
    refresh_open_x91_line_seq_file(48, br_lit, Some(b"NO_TAB_BYTES      "));
    refresh_open_x91_line_seq_file(48, br_lit, Some(tab_rec));
    close_x91_test_file(lit_spec, fstat);

    let _ignored = fs::write(tmp_p, &buggy_bytes);
    open_x91_test_file(lit_spec, 0, fstat);
    refresh_open_x91_line_seq_file(49, br_lit, None);
    assert_eq!(
        fs::read(tmp_p).ok().as_deref(),
        Some(exact_bytes.as_slice())
    );
    let mut bad_isam_spec =
        make_x91_ls_spec(98, 9, "FY", WireAssignKind::Literal(String::from(tmp_s)));
    if let Some(org) = bad_isam_spec.iter_mut().find(|&&mut b| b == 1) {
        *org = 2;
    }
    refresh_open_x91_line_seq_file(
        47,
        &CobX91FileBridge {
            spec_ptr: bad_isam_spec.as_ptr(),
            spec_len: bad_isam_spec.len(),
            ..*br_empty
        },
        None,
    );

    open_x91_test_file(lit_spec, 1, fstat);
    refresh_open_x91_line_seq_file(48, br_lit, Some(tab_rec));
    close_x91_test_file(lit_spec, fstat);
    let _ignored = fs::write(tmp_p, b"DIFFERENT\n");
    open_x91_test_file(lit_spec, 0, fstat);
    refresh_open_x91_line_seq_file(49, br_lit, None);
    close_x91_test_file(lit_spec, fstat);
}

/// Covers remaining `X'91'` bridge layout, `encode_instab_preserving_tabs` single-space column-8, and reopen branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `dispatch_x91_builtin` and `refresh_open_x91_line_seq_file` branches."
)]
fn remaining_10g_x91_reopen_and_instab_branches() {
    let _serial = serial_lock();
    let (sp_col8, _) = encode_instab_preserving_tabs(b"ABCDEFG X");
    assert_eq!(sp_col8, b"ABCDEFG X\n");

    let dev_null = fs::File::open("/dev/null").ok();
    let other_tmp = std::env::temp_dir().join("coblang_x91_other_10g.dat");
    let _ignored = fs::write(&other_tmp, b"x\n");
    let other_open = fs::File::open(&other_tmp).ok();

    let tmp_p = std::env::temp_dir().join("coblang_x91_rem_10g.dat");
    let tmp_s = tmp_p.to_string_lossy().into_owned();
    let lit_spec = make_x91_ls_spec(98, 1, "FY", WireAssignKind::Literal(tmp_s.clone()));
    let dyn_spec = make_x91_ls_spec(98, 2, "FY", WireAssignKind::DynamicBuffer);
    let mut fstat = *b"00";
    let br_empty = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: core::ptr::null(),
        spec_len: 0,
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: fstat.as_mut_ptr(),
    };
    run_x91_bridge_guard_branches(&br_empty, &mut fstat);

    let br_lit = CobX91FileBridge {
        spec_ptr: lit_spec.as_ptr(),
        spec_len: lit_spec.len(),
        ..br_empty
    };
    refresh_open_x91_line_seq_file(
        47,
        &CobX91FileBridge {
            spec_ptr: lit_spec.as_ptr(),
            spec_len: 0,
            ..br_empty
        },
        None,
    );
    refresh_open_x91_line_seq_file(
        47,
        &CobX91FileBridge {
            dyn_ptr: tmp_s.as_ptr(),
            dyn_len: 0,
            ..br_lit
        },
        None,
    );
    let env_k = "COB_X91_ENV_TMP_10G";
    let env_spec2 = make_x91_ls_spec(
        98,
        4,
        "FY",
        WireAssignKind::ExternalEnv(String::from(env_k)),
    );
    let env_miss_spec = make_x91_ls_spec(
        98,
        5,
        "FY",
        WireAssignKind::ExternalEnv(String::from("COB_X91_UNSET_VAR_10G")),
    );
    // SAFETY: Serialized under `serial_lock` with validated stack wire specs.
    unsafe {
        std::env::set_var(env_k, &tmp_s);
        refresh_open_x91_line_seq_file(
            47,
            &CobX91FileBridge {
                spec_ptr: env_spec2.as_ptr(),
                spec_len: env_spec2.len(),
                ..br_empty
            },
            None,
        );
        refresh_open_x91_line_seq_file(
            47,
            &CobX91FileBridge {
                spec_ptr: env_miss_spec.as_ptr(),
                spec_len: env_miss_spec.len(),
                ..br_empty
            },
            None,
        );
        std::env::remove_var(env_k);
    }
    run_x91_instab_rewrite_branches(&tmp_p, &tmp_s, &lit_spec, &br_lit, &br_empty, &mut fstat);
    run_x91_seek_and_dyn_reopen_branches(
        &tmp_p, &tmp_s, &lit_spec, &dyn_spec, &br_lit, &br_empty, &mut fstat,
    );
    run_x91_connector_table_and_armed_poll_branches(
        &tmp_p, &other_tmp, &lit_spec, &br_lit, &mut fstat,
    );
    drop(other_open);
    drop(dev_null);
    coblang_rt::fileio_abi::close_all_open_connectors();
    let _ignored = fs::remove_file(&other_tmp);
    let _ignored = fs::remove_file(&tmp_p);
    arm_x91_bad_char_fstat(0, -1, 0);
}

/// Opens `(96, 1)` `Sequential`, `(97, 1)` closed `LineSequential`, and `(97, 2)` open `LineSequential`
/// sibling connectors on `other_s` so `X'91'` connector-table scans exercise every skip arm.
///
/// # Arguments
///
/// * `other_s` - Sibling file path string.
#[expect(
    unsafe_code,
    reason = "Opens and closes sibling connectors through `coblang_rt_file_open` / `coblang_rt_file_close`."
)]
fn open_sibling_x91_test_connectors(other_s: &str) {
    let seq_other_spec = encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 96,
            owner_fc: 1,
        },
        file_name: String::from("FS1"),
        organization: HirFileOrganization::Sequential,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(String::from(other_s)),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 2,
        max_record_bytes: 2,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Automatic,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    });
    let ls_closed_spec =
        make_x91_ls_spec(97, 1, "FC", WireAssignKind::Literal(String::from(other_s)));
    let ls_other_spec =
        make_x91_ls_spec(97, 2, "FO", WireAssignKind::Literal(String::from(other_s)));
    let mut st = *b"00";
    // SAFETY: Validated stack wire specs and 2-byte `st` buffer.
    unsafe {
        for sp in [&seq_other_spec, &ls_closed_spec, &ls_other_spec] {
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
                sp.as_ptr(),
                sp.len(),
                core::ptr::null(),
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
        }
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            ls_closed_spec.as_ptr(),
            ls_closed_spec.len(),
            0,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Exercises multi-connector `X'91'` lookup skips and armed `FILE STATUS` `"71"` polling across `READ`.
///
/// # Arguments
///
/// * `tmp_p` - Target `LINE SEQUENTIAL` file path.
/// * `other_tmp` - Sibling non-matching file path.
/// * `lit_spec` - Encoded `LINE SEQUENTIAL` wire spec for `tmp_p`.
/// * `br_lit` - Bridge descriptor referencing `lit_spec`.
/// * `fstat` - Mutable 2-byte `FILE STATUS` buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_file_*` and `coblang_rt_check_based` across armed `X'91'` `46` connectors."
)]
fn run_x91_connector_table_and_armed_poll_branches(
    tmp_p: &std::path::Path,
    other_tmp: &std::path::Path,
    lit_spec: &[u8],
    br_lit: &CobX91FileBridge,
    fstat: &mut [u8; 2],
) {
    let other_s = other_tmp.to_string_lossy().into_owned();
    let _ignored = fs::write(tmp_p, b"\x1F\n\x1E\n");
    *fstat = *b"00";
    open_sibling_x91_test_connectors(&other_s);

    // SAFETY: Validated stack wire specs, record buffer, and 2-byte `fstat` buffer.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        *fstat = *b"00";
        refresh_open_x91_line_seq_file(46, br_lit, None);
        open_sibling_x91_test_connectors(&other_s);

        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
        );
        assert_eq!(fstat, b"00");

        let mut rbuf = [0_u8; 18];
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_read(
            lit_spec.as_ptr(),
            lit_spec.len(),
            rbuf.as_mut_ptr(),
            18,
            0,
            0,
            core::ptr::null(),
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
        );
        assert_eq!(fstat, b"71");
    }

    coblang_rt::fileio_abi::close_all_open_connectors();
    *fstat = *b"00";
    arm_x91_bad_char_fstat(fstat.as_mut_ptr() as usize, -9999, 0);
    poll_armed_x91_bad_char_fstat();
    assert_eq!(fstat, b"71");
}

/// Runs all Track 10G `coblang-rt-abi` builtin, POSIX, `CobFieldAttr`, and `m11_abi` scenarios sequentially.
#[test]
fn track_10g_rt_abi_all_scenarios() {
    hosted_globals_and_fork_waitpid_branches();
    cob_field_attr_defaults_and_real_binary_branches();
    check_based_x91_status_offset_branches();
    check_based_signal_regime_child_branch();
    resolve_entry_and_external_size_mismatch_branches();
    hosted_and_sized_integer_codec_coverage();
    invoke_scalar_and_fork_waitpid_coverage();
    getopt_short_and_long_coverage();
    exit_error_proc_and_x91_coverage();
    additional_10g_dispatch_sleep_and_hosted_branches();
    additional_10g_meta_dispatch_and_proc_branches();
    additional_10g_getopt_branches();
    additional_10g_live_x91_branches();
    remaining_10g_builtins_edge_and_getopt_branches();
    remaining_10g_x91_reopen_and_instab_branches();
}
