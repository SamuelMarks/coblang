//! Modularized integration tests for `phase6_abi_gap_closure_suite`.

use coblang_common::{DigitCount, Result, ScaleFactor, register_host_env_lookup};
use coblang_decimal::{FixedDecimal, OverpunchDialect, PackedSignPolicy};
use coblang_dynload::{ResolvedEntrySymbol, register_in_binary_module};
use coblang_hir::{
    BlankZeroSpec, HirDisplayStyle, HirFileAccessMode, HirFileLockMode, HirFileOptionality,
    HirFileOrganization, HirKeySegment, HirPrintAdvancingMode, HirRecordFormat, HirType,
    JustifiedSpec, NumericSignSpec,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pic::MoveFieldDesc;
use coblang_rt::cob_lifecycle_abi::{
    cob_call_checked_inner, cob_enter_exception_check, cob_finish_exception_check, cob_sig_handler,
    has_pending_wasm_exception_jump, lookup_live_symbol_name_by_addr,
    record_exception_check_diag_text, try_intercept_stop_run_or_fatal,
};
use coblang_rt::fileio_abi::test_support::{file_close, file_open, file_write};
use coblang_rt::fileio_abi::{
    CBL_OC_COMMIT, CBL_OC_ROLLBACK, EXTFH, INLINE_FLAG_HAS_ON, active_path_or_empty,
    close_all_open_connectors, coblang_rt_tx_enroll_file, coblang_rt_tx_enroll_ws,
    set_suppress_fatal_exit_for_tests, try_dispatch_vfile_from_call_invoke,
};
use coblang_rt::m11_abi::coblang_rt_check_based;
use coblang_rt::m11_abi::coblang_rt_dyntbl_control;
use coblang_rt::m12_abi::{
    coblang_rt_m12_begin, coblang_rt_m12_eval_bytes, coblang_rt_m12_eval_to_dec,
    coblang_rt_m12_pop_dec_arg, coblang_rt_m12_push_bytes_arg, coblang_rt_m12_push_omitted_arg,
    reset_m12_state, resolve_module_path_from_arg0_with_cwd, resolve_module_path_from_runtime_arg0,
};
use coblang_rt::m13_abi::{
    coblang_rt_m13_clear_last_exception, coblang_rt_m13_debug_prepare,
    coblang_rt_m13_propagate_raising, coblang_rt_m13_raise, format_sigterm_termination_report,
    handle_sigterm_request_in_continue_after, reset_m13_state,
};
use coblang_rt::with_c_abi_state;
use coblang_rt::xml_json_oo_abi::test_support::reset_m20_state;
use coblang_rt::xml_json_oo_abi::{
    coblang_rt_m20_oo_begin_invoke, coblang_rt_m20_oo_invoke, coblang_rt_m20_oo_reg_class,
};
use coblang_rt::{
    cob_stop_run, cob_tidy, coblang_rt_async_probe_callee, coblang_rt_async_spawn_fn,
    coblang_rt_async_wait, coblang_rt_call_invoke, coblang_rt_comm_count, coblang_rt_comm_purge,
    coblang_rt_comm_receive, coblang_rt_comm_send, coblang_rt_comm_toggle,
    coblang_rt_get_call_param, coblang_rt_mcs_receive, coblang_rt_mcs_send,
    coblang_rt_vfs_mount_file, coblang_rt_vfs_reset, coblang_rt_vfs_unlink, posix_exit,
    reset_cobol2023_runtime_state, set_force_memory_vfs_mode, set_virtual_stdio_enabled,
};
use coblang_rt_core::comm::{
    CommCdDirKind, CommSendIndWireMode, CommSendPayloadPresence, CommSendWireMeta,
};
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_rt_core::fileio_wire::{
    FileConnectorWireExt, FileConnectorWireSpec, WireAssignKind, WireConnectorIdentity,
    encode_file_connector_spec_with_ext,
};
use coblang_rt_core::with_global_runtime;
#[cfg(unix)]
use std::ffi::c_int;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// Child test slice `phase6_wasm_polling_and_comm_abi`.
mod phase6_wasm_polling_and_comm_abi;
/// Child test slice `phase6_wasm_polling_and_comm_abi_ext1`.
mod phase6_wasm_polling_and_comm_abi_ext1;

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `fork`/`waitpid` declarations for testing exit-flushing child paths."
)]
unsafe extern "C" {
    /// Forks an isolated child process.
    fn fork() -> c_int;
    /// Waits for child `pid` termination.
    ///
    /// # Arguments
    ///
    /// * `pid` - Child process identifier.
    /// * `status` - Output exit status word.
    /// * `options` - Wait options bitmask.
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
}

use crate::common_locks::GLOBAL_RT_ABI_LOCK as PHASE6_SUITE_LOCK;

/// Monotonic counter disambiguating scratch directories in this suite.
static PHASE6_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Thread-safe environment override map backing [`lookup_phase6_env`].
static PHASE6_ENV_MAP: Mutex<std::collections::BTreeMap<String, String>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Acquires [`PHASE6_SUITE_LOCK`] and resets shared runtime state cleanly.
fn lock_phase6_suite() -> MutexGuard<'static, ()> {
    let guard = PHASE6_SUITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    register_host_env_lookup(None);
    set_force_memory_vfs_mode(false);
    set_virtual_stdio_enabled(false);
    coblang_rt_vfs_reset();
    close_all_open_connectors();
    set_suppress_fatal_exit_for_tests(true);
    reset_cobol2023_runtime_state();
    reset_m12_state();
    reset_m13_state();
    reset_m20_state();
    cob_tidy();
    guard
}

/// Looks up `key` inside [`PHASE6_ENV_MAP`] when installed as host environment callback.
///
/// # Arguments
///
/// * `key` - Environment variable name.
fn lookup_phase6_env(key: &str) -> Option<String> {
    PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        .cloned()
}

/// Inserts or removes `key` inside [`PHASE6_ENV_MAP`].
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Optional value (`None` removes `key`).
fn set_phase6_env(key: &str, val: Option<&str>) {
    let mut map = PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(v) = val {
        let _ignored = map.insert(String::from(key), String::from(v));
    } else {
        let _ignored = map.remove(key);
    }
}

/// Creates a fresh temporary directory for file-backed transactional tests.
///
/// # Arguments
///
/// * `tag` - Descriptive suffix.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` fails.
fn make_phase6_dir(tag: &str) -> Result<PathBuf> {
    let id = PHASE6_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-p6-{}-{tag}-{id}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Encodes a [`HirType`] into serialized [`RuntimeFieldSpec`] bytes.
///
/// # Arguments
///
/// * `ty` - Field HIR type.
fn encode_ty_spec(ty: HirType) -> Vec<u8> {
    encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty,
            decimal_char: b'.',
            currency_symbol: '$',
            overpunch: OverpunchDialect::AsciiGnu,
            display_style: HirDisplayStyle::IsoPicWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    })
}

/// Sample synchronous/async callee returning `0`.
const extern "C" fn async_callee_ok() -> i32 {
    0
}

/// Sample unregistered C-ABI function returning `19`.
const extern "C" fn unregistered_raw_callee() -> i32 {
    19
}

/// Sample async task callback returning `-1` to trigger `EC-ASYNC-FAILED`.
///
/// # Safety
///
/// Performs no memory dereferences and is always safe to call.
#[expect(
    unsafe_code,
    reason = "Matches `AsyncTaskEntryFn` (`unsafe extern \"C\" fn() -> i32`)."
)]
const unsafe extern "C" fn async_task_fail() -> i32 {
    -1
}

/// Sample async task callback returning `0`.
///
/// # Safety
///
/// Performs no memory dereferences and is always safe to call.
#[expect(
    unsafe_code,
    reason = "Matches `AsyncTaskEntryFn` (`unsafe extern \"C\" fn() -> i32`)."
)]
const unsafe extern "C" fn async_task_ok() -> i32 {
    0
}

/// Callee invoking `cob_stop_run(7)` inside WASM polling exception check.
extern "C" fn callee_triggers_stop_run() -> i32 {
    cob_stop_run(7);
    0
}

/// Exercises MCS `KEEPING`/`ENDING` conversation transitions and closed-handle errors on `SEND` and `RECEIVE`.
///
/// # Panics
///
/// Exercises MCS `SEND`/`RECEIVE ... ENDING` and subsequent closed-conversation send rejection on `h1_copy`.
///
/// # Arguments
///
/// * `h1_copy` - Active 8-byte conversation handle.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` with valid 8-byte conversation handles."
)]
fn verify_mcs_conversation_ending_and_closed_send(h1_copy: [u8; 8]) {
    let mut rx = [0_u8; 4];
    let mut h1_end = h1_copy;
    let mut h1_rx_end = h1_copy;
    let mut h1_closed = h1_copy;
    // SAFETY: Stack buffers `rx`, `h1_end`, `h1_rx_end`, and `h1_closed` are valid for their declared byte lengths.
    unsafe {
        assert_eq!(
            coblang_rt_mcs_send(
                ptr::null(),
                0,
                b"C2".as_ptr(),
                2,
                h1_end.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                1
            ),
            0
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                ptr::null(),
                0,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h1_rx_end.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                2
            ),
            0
        );
        assert_eq!(u64::from_ne_bytes(h1_rx_end), 0);
        assert_eq!(
            coblang_rt_mcs_send(
                ptr::null(),
                0,
                b"C3".as_ptr(),
                2,
                h1_closed.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                0x10
            ),
            -1
        );
    }
}

/// Invokes `coblang_rt_dyntbl_control` over mutable stack handle and 8-byte capacity slots with optional prototype bytes.
///
/// # Arguments
///
/// * `op` - Packed `(elem_bytes << 8) | opcode`.
/// * `h_slot` - Stack handle slot.
/// * `cap_slot` - Stack 8-byte capacity slot.
/// * `arg_val` - 1-based subscript or byte size argument.
/// * `bounds` - Packed `(max_to << 32) | min_from`.
/// * `proto` - Optional element prototype bytes.
#[expect(
    unsafe_code,
    reason = "Forwards stack handle/capacity references to `coblang_rt_dyntbl_control`."
)]
fn dyntbl_call(
    op: i64,
    h_slot: &mut *mut u8,
    cap_slot: &mut [u8; 8],
    arg_val: i64,
    bounds: i64,
    proto: Option<&[u8]>,
) -> *mut u8 {
    let (p_ptr, p_len) = proto.map_or((ptr::null(), 0_i64), |b| {
        (b.as_ptr(), i64::try_from(b.len()).unwrap_or(0))
    });
    // SAFETY: `h_slot`, `cap_slot`, and `proto` are live stack/slice references.
    unsafe {
        coblang_rt_dyntbl_control(
            op,
            &raw mut *h_slot,
            cap_slot.as_mut_ptr(),
            arg_val,
            bounds,
            p_ptr,
            p_len,
        )
    }
}

/// Stages a decimal string onto the M12 evaluation frame via `DecimalEvalStack`.
///
/// # Arguments
///
/// * `lit` - Decimal literal string.
///
/// # Panics
///
/// Panics if `coblang_rt_m12_pop_dec_arg` fails.
fn push_m12_dec(lit: &str) {
    let dec = FixedDecimal::parse_str(lit).unwrap_or(FixedDecimal::ZERO);
    with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(dec));
    assert_eq!(coblang_rt_m12_pop_dec_arg(), 0);
}

/// Evaluates a numeric M12 intrinsic `id` with `dec_args` and pops the resulting [`FixedDecimal`].
///
/// # Arguments
///
/// * `id` - Target [`IntrinsicId`].
/// * `dec_args` - Decimal string arguments to stage.
fn eval_m12_num(id: IntrinsicId, dec_args: &[&str]) {
    let _ignored = coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
    for &s in dec_args {
        push_m12_dec(s);
    }
    let _ignored = coblang_rt_m12_eval_to_dec();
    with_global_runtime(|rt| {
        let _ignored = rt.decimal_stack_mut().pop_decimal();
    });
}

/// Builds a [`FileConnectorWireSpec`] for transactional `fileio_abi` coverage tests.
///
/// # Arguments
///
/// * `unit_fc` - `(owner_unit, owner_fc)` pair.
/// * `name` - Logical COBOL file name.
/// * `org` - File organization.
/// * `path` - Literal target filesystem path.
fn make_tx_wire_spec(
    unit_fc: (u32, u32),
    name: &str,
    org: HirFileOrganization,
    path: &Path,
) -> Vec<u8> {
    let mut spec = FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: unit_fc.0,
            owner_fc: unit_fc.1,
        },
        file_name: String::from(name),
        organization: org,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(path.to_string_lossy().into_owned()),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Default,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    };
    if org == HirFileOrganization::Indexed {
        spec.primary_key_segments = vec![HirKeySegment {
            offset: 0,
            length: 4,
        }];
    }
    let ext = FileConnectorWireExt {
        primary_apply_collation: true,
        ..FileConnectorWireExt::default()
    };
    encode_file_connector_spec_with_ext(&spec, &ext)
}

/// No-op `SiglongjmpBridgeFn` callback recording invocation without jumping.
///
/// # Arguments
///
/// * `_env` - Opaque caller jump buffer pointer.
/// * `_code` - Jump reason code.
///
/// # Safety
///
/// Performs no pointer dereferences and returns normally.
#[expect(
    unsafe_code,
    reason = "Matches `SiglongjmpBridgeFn` (`unsafe extern \"C\" fn(*mut c_void, c_int)`)."
)]
const unsafe extern "C" fn noop_siglongjmp_bridge(_env: *mut core::ffi::c_void, _code: i32) {}

/// Dummy `CobolThunkFn` callback used for `coblang_rt_register_static_entry` flag-16 alias registration.
///
/// # Arguments
///
/// * `_argc` - Argument count.
/// * `_argv` - Argument pointer vector.
///
/// # Safety
///
/// Performs no pointer dereferences and returns `41`.
#[expect(
    unsafe_code,
    reason = "Matches `CobolThunkFn` (`unsafe extern \"C\" fn(i32, *const u64) -> i64`)."
)]
const unsafe extern "C" fn sample_flag16_thunk(_argc: i32, _argv: *const u64) -> i64 {
    41
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `pipe`, `write`, `close`, `dup`, `dup2`, and `signal` declarations for non-blocking fd tests."
)]
unsafe extern "C" {
    /// Creates an anonymous `[read_fd, write_fd]` POSIX pipe pair.
    ///
    /// # Arguments
    ///
    /// * `fds` - Two-element `[c_int; 2]` output buffer.
    fn pipe(fds: *mut c_int) -> c_int;
    /// Writes `count` bytes from `buf` to file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Destination file descriptor.
    /// * `buf` - Source byte buffer pointer.
    /// * `count` - Number of bytes to write.
    fn write(fd: c_int, buf: *const core::ffi::c_void, count: usize) -> isize;
    /// Closes file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to close.
    fn close(fd: c_int) -> c_int;
    /// Duplicates file descriptor `fd` to the lowest unused descriptor.
    ///
    /// # Arguments
    ///
    /// * `fd` - Source file descriptor.
    fn dup(fd: c_int) -> c_int;
    /// Duplicates `oldfd` onto `newfd`.
    ///
    /// # Arguments
    ///
    /// * `oldfd` - Source file descriptor.
    /// * `newfd` - Target file descriptor number.
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    /// Installs a POSIX signal disposition for `sig`, returning the previous handler word.
    ///
    /// # Arguments
    ///
    /// * `sig` - Signal number (`13` = `SIGPIPE`).
    /// * `handler` - Handler address or `SIG_IGN` (`1`).
    fn signal(sig: c_int, handler: usize) -> usize;
}

/// Exercises `Cobol74` post-I/O status mapping, `MemoryVfs` missing-file closed-WAL rollback, and broken-pipe `COMMIT` flush failure.
///
/// # Arguments
///
/// * `dir` - Temporary scratch directory for native test files.
///
/// # Errors
///
/// Returns `CoblangError` if wire-spec decoding fails.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_vfs_unlink` and POSIX `pipe`/`dup2`/`signal` for broken-pipe flush testing."
)]
fn exercise_cobol74_vfs_wal_and_fifo_commit_fault(dir: &Path) -> Result<()> {
    use coblang_rt_core::fileio_wire::{FileDialectProfile, decode_file_connector_spec_with_ext};

    let mut st = *b"00";
    let base_w = make_tx_wire_spec(
        (722, 0),
        "C74_SEQ",
        HirFileOrganization::Sequential,
        &dir.join("c74.seq"),
    );
    let (spec_c74, mut ext_c74) = decode_file_connector_spec_with_ext(&base_w)?;
    ext_c74.dialect = FileDialectProfile::Cobol74;
    let w_c74 = encode_file_connector_spec_with_ext(&spec_c74, &ext_c74);
    let _ignored = file_open(Some(&w_c74), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_c74), 0, Some(&mut st), 0);
    assert_eq!(&st, b"00");

    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    let w_vfs_ix = make_tx_wire_spec(
        (723, 0),
        "VFS_RB_MISS_IX",
        HirFileOrganization::Indexed,
        Path::new("vfs_rb_miss.idx"),
    );
    let _ignored = file_open(
        Some(&w_vfs_ix),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_write(
        Some(&w_vfs_ix),
        Some(b"K001DATA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_vfs_ix), 0, Some(&mut st), 0);
    // SAFETY: `"vfs_rb_miss.idx"` is a valid 15-byte slice.
    unsafe {
        let _ignored = coblang_rt_vfs_unlink(b"vfs_rb_miss.idx".as_ptr(), 15);
    }
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_all_open_connectors();
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();

    #[cfg(unix)]
    {
        let slab_p = dir.join("tx_slab_fault.seq");
        // SAFETY: Probes lowest free fd before `file_open` so we know the `File` fd opened by `SequentialFileEngine`.
        let expected_fd = unsafe {
            let pfd = dup(0);
            assert!(pfd >= 0);
            let _ignored = close(pfd);
            pfd
        };
        let w_slab = make_tx_wire_spec(
            (724, 0),
            "SLAB_FAULT_SEQ",
            HirFileOrganization::Sequential,
            &slab_p,
        );
        let _ignored = file_open(Some(&w_slab), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        assert_eq!(&st, b"00");
        let _ignored = file_write(
            Some(&w_slab),
            Some(b"BUF_REC1"),
            (0, 0),
            (1, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"00");
        let mut pfds = [0 as c_int; 2];
        // SAFETY: Replaces `expected_fd` with a readerless pipe write end while `SIGPIPE` is `SIG_IGN`.
        let prev_sig = unsafe {
            let s = signal(13, 1);
            assert_eq!(pipe(pfds.as_mut_ptr()), 0);
            let [pr, pw] = pfds;
            let _ignored = close(pr);
            assert_eq!(dup2(pw, expected_fd), expected_fd);
            let _ignored = close(pw);
            s
        };
        assert_eq!(CBL_OC_COMMIT(), 30);
        cob_tidy();
        // SAFETY: Restores the previous `SIGPIPE` disposition.
        unsafe {
            let _ignored = signal(13, prev_sig);
        }
    }
    #[cfg(windows)]
    exercise_windows_lockfile_commit_fault(dir)?;
    Ok(())
}

/// Exercises the `!flush_ok` branch of `CBL_OC_COMMIT` on Windows using a mandatory `LockFileEx` byte-range lock.
///
/// # Arguments
///
/// * `dir` - Scratch directory for the sequential file fixture.
///
/// # Errors
///
/// Returns `CoblangError` if opening the secondary lock handle fails.
///
/// # Panics
///
/// Panics if `LockFileEx` fails or `CBL_OC_COMMIT()` does not return status `30`.
#[cfg(windows)]
fn exercise_windows_lockfile_commit_fault(dir: &Path) -> Result<()> {
    use core::ffi::c_void;
    use std::os::windows::io::AsRawHandle as _;

    /// Minimal Win32 `OVERLAPPED` layout for mandatory byte-range lock injection.
    #[repr(C)]
    struct Win32LockOverlapped {
        /// Internal OS status word.
        internal: usize,
        /// Internal OS byte-count word.
        internal_high: usize,
        /// Lower 32 bits of lock byte offset.
        offset: u32,
        /// Upper 32 bits of lock byte offset.
        offset_high: u32,
        /// Event handle (`null`).
        h_event: *mut c_void,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32!LockFileEx`/`UnlockFileEx` declarations for `CBL_OC_COMMIT` flush-error test."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Acquires a mandatory Win32 byte-range lock on `hFile`.
        ///
        /// # Arguments
        ///
        /// * `hFile` - Open Win32 file handle.
        /// * `dwFlags` - `LOCKFILE_*` flags.
        /// * `dwReserved` - Reserved (`0`).
        /// * `nNumberOfBytesToLockLow` - Lower 32 bits of lock length.
        /// * `nNumberOfBytesToLockHigh` - Upper 32 bits of lock length.
        /// * `lpOverlapped` - `OVERLAPPED` byte-offset descriptor.
        fn LockFileEx(
            hFile: *mut c_void,
            dwFlags: u32,
            dwReserved: u32,
            nNumberOfBytesToLockLow: u32,
            nNumberOfBytesToLockHigh: u32,
            lpOverlapped: *mut Win32LockOverlapped,
        ) -> i32;
        /// Releases a mandatory Win32 byte-range lock on `hFile`.
        ///
        /// # Arguments
        ///
        /// * `hFile` - Open Win32 file handle.
        /// * `dwReserved` - Reserved (`0`).
        /// * `nNumberOfBytesToUnlockLow` - Lower 32 bits of lock length.
        /// * `nNumberOfBytesToUnlockHigh` - Upper 32 bits of lock length.
        /// * `lpOverlapped` - `OVERLAPPED` byte-offset descriptor.
        fn UnlockFileEx(
            hFile: *mut c_void,
            dwReserved: u32,
            nNumberOfBytesToUnlockLow: u32,
            nNumberOfBytesToUnlockHigh: u32,
            lpOverlapped: *mut Win32LockOverlapped,
        ) -> i32;
    }

    let mut st = [b'0'; 2];
    let slab_p = dir.join("tx_slab_fault_win.seq");
    let w_slab = make_tx_wire_spec(
        (724, 0),
        "SLAB_FAULT_SEQ",
        HirFileOrganization::Sequential,
        &slab_p,
    );
    let _ignored = file_open(Some(&w_slab), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"00");
    let _ignored = file_write(
        Some(&w_slab),
        Some(b"BUF_REC1"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let blocker = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&slab_p)?;
    let mut ov = Win32LockOverlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        h_event: ptr::null_mut(),
    };
    #[expect(
        unsafe_code,
        reason = "Locks bytes `0..64` on a separate handle so `CBL_OC_COMMIT` `WriteFile` fails with `ERROR_LOCK_VIOLATION`."
    )]
    // SAFETY: `blocker` is a valid open `File` handle and `ov` is a valid stack `OVERLAPPED` struct.
    unsafe {
        assert_ne!(
            LockFileEx(blocker.as_raw_handle(), 0x0000_0003, 0, 64, 0, &raw mut ov),
            0
        );
        assert_eq!(CBL_OC_COMMIT(), 30);
        let _ignored = UnlockFileEx(blocker.as_raw_handle(), 0, 64, 0, &raw mut ov);
    }
    drop(blocker);
    cob_tidy();
    Ok(())
}

/// Exercises `coblang_rt_async_probe_callee` across named, null, registered-ptr, raw-ptr, and invalid-ptr modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_async_probe_callee` C-ABI pointer resolution paths."
)]
fn cobol2023_async_probe_callee_all_modes_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    register_in_binary_module(
        "ASYNC_OK_MOD",
        ResolvedEntrySymbol::from_fn(async_callee_ok),
    );
    let reg_ptr = async_callee_ok as *const u8;
    let raw_ptr = unregistered_raw_callee as *const u8;

    // SAFETY: All C strings and slice/function pointers satisfy `coblang_rt_async_probe_callee`.
    unsafe {
        assert_eq!(
            coblang_rt_async_probe_callee(c"MAIN".as_ptr(), b"ASYNC_OK_MOD".as_ptr(), 12, 0),
            reg_ptr
        );
        assert_eq!(
            coblang_rt_async_probe_callee(ptr::null(), b"ASYNC_OK_MOD".as_ptr(), 12, 1),
            reg_ptr
        );
        assert!(
            coblang_rt_async_probe_callee(c"MAIN".as_ptr(), b"NO_ASYNC_MOD_99".as_ptr(), 15, 1)
                .is_null()
        );
        assert!(coblang_rt_async_probe_callee(c"MAIN".as_ptr(), ptr::null(), -1, 1).is_null());
        assert_eq!(
            coblang_rt_async_probe_callee(c"MAIN".as_ptr(), reg_ptr, -1, 0),
            reg_ptr
        );
        assert_eq!(
            coblang_rt_async_probe_callee(c"MAIN".as_ptr(), raw_ptr, -1, 0),
            raw_ptr
        );
        assert!(
            coblang_rt_async_probe_callee(
                c"MAIN".as_ptr(),
                ptr::without_provenance::<u8>(1),
                -1,
                1
            )
            .is_null()
        );
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `coblang_rt_async_spawn_fn`, `coblang_rt_async_wait`, and `reset_cobol2023_runtime_state` across all slot states.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_async_spawn_fn` and `coblang_rt_async_wait` C-ABI functions."
)]
fn cobol2023_async_spawn_wait_and_reset_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: Task callbacks and stack handle arrays remain valid throughout every call.
    unsafe {
        assert_eq!(coblang_rt_async_spawn_fn(None, 0), 0);
        let mut comp = -1_i64;
        assert_eq!(coblang_rt_async_wait(ptr::null(), 1, 1, &raw mut comp), -1);
        assert_eq!(comp, 0);
        let dummy = [1_u64];
        assert_eq!(
            coblang_rt_async_wait(dummy.as_ptr(), 0, 0, ptr::null_mut()),
            -1
        );

        reset_cobol2023_runtime_state();
        assert_eq!(coblang_rt_async_spawn_fn(Some(async_task_ok), 1), 0);
        let detached_slot = [1_u64];
        assert_eq!(
            coblang_rt_async_wait(detached_slot.as_ptr(), 1, 1, &raw mut comp),
            -1
        );
        let zero_slot = [0_u64];
        assert_eq!(
            coblang_rt_async_wait(zero_slot.as_ptr(), 1, 1, ptr::null_mut()),
            -1
        );
        let unknown_slot = [999_u64];
        assert_eq!(
            coblang_rt_async_wait(unknown_slot.as_ptr(), 1, 1, &raw mut comp),
            -1
        );

        let h_ok = coblang_rt_async_spawn_fn(Some(async_task_ok), 0);
        let ok_arr = [h_ok];
        assert_eq!(
            coblang_rt_async_wait(ok_arr.as_ptr(), 1, 0, ptr::null_mut()),
            0
        );
        assert_eq!(
            coblang_rt_async_wait(ok_arr.as_ptr(), 1, 1, &raw mut comp),
            -2
        );

        let h_ok2 = coblang_rt_async_spawn_fn(Some(async_task_ok), 0);
        let second_ok_arr = [h_ok2];
        assert_eq!(
            coblang_rt_async_wait(second_ok_arr.as_ptr(), 1, 0, &raw mut comp),
            0
        );
        assert_eq!(comp, 1);

        let h_fail = coblang_rt_async_spawn_fn(Some(async_task_fail), 0);
        let fail_arr = [h_fail];
        assert_eq!(
            coblang_rt_async_wait(fail_arr.as_ptr(), 1, 1, &raw mut comp),
            -3
        );

        let _unawaited = coblang_rt_async_spawn_fn(Some(async_task_ok), 0);
        reset_cobol2023_runtime_state();
    }
    core::hint::black_box(Ok(()))
}

/// Exercises stateless MCS `SEND`/`RECEIVE` null guards, invalid tags, payload truncation, and empty queue polling.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` stateless C-ABI paths."
)]
fn cobol2023_mcs_stateless_guards_and_truncation_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: All pointer/length pairs are valid stack buffers or intentional null-guard inputs.
    unsafe {
        let mut rx4 = [0_u8; 4];
        assert_eq!(
            coblang_rt_mcs_send(
                b"Q1".as_ptr(),
                2,
                ptr::null(),
                4,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                b"Q1".as_ptr(),
                2,
                ptr::null_mut(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                -1,
                0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_send(
                b" ".as_ptr(),
                1,
                b"M".as_ptr(),
                1,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                b" ".as_ptr(),
                1,
                rx4.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                -1,
                0x10
            ),
            -1
        );
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises stateless MCS payload truncation, `ENDING` flag mismatch, and empty queue polling.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` stateless C-ABI paths."
)]
fn cobol2023_mcs_stateless_truncation_and_poll_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: Stack receive buffer `rx4` and static byte slices remain valid for every call.
    unsafe {
        let mut rx4 = [0_u8; 4];
        assert_eq!(
            coblang_rt_mcs_send(
                b"S1".as_ptr(),
                2,
                b"HI".as_ptr(),
                2,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                0
            ),
            0
        );
        assert_eq!(
            coblang_rt_mcs_send(
                b"S1".as_ptr(),
                2,
                b"LONGMSG".as_ptr(),
                7,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                1
            ),
            0
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                b"S1".as_ptr(),
                2,
                rx4.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                -1,
                0
            ),
            0
        );
        assert_eq!(&rx4, b"HI  ");
        assert_eq!(
            coblang_rt_mcs_receive(
                b"S1".as_ptr(),
                2,
                rx4.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                -1,
                2 | 0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                b"S1".as_ptr(),
                2,
                rx4.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                -1,
                0
            ),
            0
        );
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises `read_conv_handle_id` and `write_conv_handle_id` across alphanumeric, invalid-numeric, binary, bad-spec, and `Bit` specs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` conversation handle field codecs."
)]
fn cobol2023_mcs_handle_codecs_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let alpha_spec = encode_ty_spec(HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    });
    let num_spec = encode_ty_spec(HirType::ZonedDecimal {
        digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });

    // SAFETY: Stack handle buffers and encoded field specs remain valid for every call.
    unsafe {
        let mut h_alpha = *b"00000000";
        assert_eq!(
            coblang_rt_mcs_send(
                b"C_AL".as_ptr(),
                4,
                b"A".as_ptr(),
                1,
                h_alpha.as_mut_ptr(),
                8,
                alpha_spec.as_ptr(),
                alpha_spec.len(),
                1
            ),
            0
        );
        let mut h_bad_num = *b"ABCD";
        assert_eq!(
            coblang_rt_mcs_send(
                b"C_BN".as_ptr(),
                4,
                b"A".as_ptr(),
                1,
                h_bad_num.as_mut_ptr(),
                4,
                num_spec.as_ptr(),
                num_spec.len(),
                1
            ),
            0
        );
        let mut h_bin8 = 0_u64.to_ne_bytes();
        assert_eq!(
            coblang_rt_mcs_send(
                b"C_B8".as_ptr(),
                4,
                b"A".as_ptr(),
                1,
                h_bin8.as_mut_ptr(),
                8,
                b"bad".as_ptr(),
                3,
                1
            ),
            0
        );
        assert_ne!(u64::from_ne_bytes(h_bin8), 0);
        assert_eq!(
            coblang_rt_mcs_send(
                ptr::null(),
                0,
                b"B".as_ptr(),
                1,
                h_bin8.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                1
            ),
            0
        );
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises `read_conv_handle_id` and `write_conv_handle_id` over `Bit` and 4-byte raw conversation handles.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` conversation handle `Bit` codecs."
)]
fn cobol2023_mcs_bit_handle_codecs_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let bit_spec = encode_ty_spec(HirType::Bit { bit_len: 8 });
    // SAFETY: Stack handle buffers and encoded field specs remain valid for every call.
    unsafe {
        let mut bit_handle8 = [0_u8; 8];
        assert_eq!(
            coblang_rt_mcs_send(
                b"C_BT".as_ptr(),
                4,
                b"A".as_ptr(),
                1,
                bit_handle8.as_mut_ptr(),
                8,
                bit_spec.as_ptr(),
                bit_spec.len(),
                1
            ),
            0
        );
        let mut h_raw4 = [0_u8; 4];
        assert_eq!(
            coblang_rt_mcs_send(
                b"C_R4".as_ptr(),
                4,
                b"A".as_ptr(),
                1,
                h_raw4.as_mut_ptr(),
                4,
                bit_spec.as_ptr(),
                bit_spec.len(),
                1
            ),
            0
        );
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises MCS conversation error guards and `KEEPING`/`ENDING` conversation transitions on `SEND` and `RECEIVE`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` conversation lifecycle."
)]
fn cobol2023_mcs_conversation_lifecycle_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: Stack buffers remain valid for the duration of every C-ABI call.
    unsafe {
        let mut h_zero = 0_u64.to_ne_bytes();
        let mut h_bad = 9999_u64.to_ne_bytes();
        let mut rx = [0_u8; 4];
        assert_eq!(
            coblang_rt_mcs_send(
                b"EP".as_ptr(),
                2,
                b"X".as_ptr(),
                1,
                h_zero.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                2 | 0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_send(
                ptr::null(),
                0,
                b"X".as_ptr(),
                1,
                h_zero.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_send(
                b"EP".as_ptr(),
                2,
                b"X".as_ptr(),
                1,
                h_bad.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                ptr::null(),
                0,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h_zero.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                0x10
            ),
            -1
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                b"EP".as_ptr(),
                2,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h_bad.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                0x10
            ),
            -1
        );
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises MCS conversation `KEEPING` and `ENDING` handle lifecycle transitions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` conversation transitions."
)]
fn cobol2023_mcs_conversation_keeping_and_ending_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: Stack buffers remain valid for the duration of every C-ABI call.
    let h1_copy = unsafe {
        let mut rx = [0_u8; 4];

        assert_eq!(
            coblang_rt_mcs_send(
                b"EP".as_ptr(),
                2,
                b"S0".as_ptr(),
                2,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                0
            ),
            0
        );
        let mut h1 = 0_u64.to_ne_bytes();
        assert_eq!(
            coblang_rt_mcs_send(
                b"EP".as_ptr(),
                2,
                b"C1".as_ptr(),
                2,
                h1.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                1
            ),
            0
        );
        let saved = h1;
        assert_eq!(
            coblang_rt_mcs_receive(
                ptr::null(),
                0,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h1.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                1
            ),
            0
        );
        saved
    };
    verify_mcs_conversation_ending_and_closed_send(h1_copy);
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises MCS `SEND ... ENDING`, closed-conversation `RECEIVE` errors, and timed `Condvar` waits.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` `ENDING` and timed wait paths."
)]
fn cobol2023_mcs_send_ending_and_wait_timeout_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: Stack buffers remain valid for every C-ABI call.
    unsafe {
        let mut rx = [0_u8; 4];
        let mut h2 = 0_u64.to_ne_bytes();
        assert_eq!(
            coblang_rt_mcs_send(
                b"EP2".as_ptr(),
                3,
                b"M1".as_ptr(),
                2,
                h2.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                1
            ),
            0
        );
        let h2_saved = h2;
        assert_eq!(
            coblang_rt_mcs_send(
                ptr::null(),
                0,
                b"M2".as_ptr(),
                2,
                h2.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                2
            ),
            0
        );
        assert_eq!(u64::from_ne_bytes(h2), 0);
        let mut h2_r = h2_saved;
        assert_eq!(
            coblang_rt_mcs_receive(
                ptr::null(),
                0,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h2_r.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                1
            ),
            0
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                ptr::null(),
                0,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h2_r.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                1
            ),
            0
        );
        assert_eq!(
            coblang_rt_mcs_receive(
                ptr::null(),
                0,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                h2_r.as_mut_ptr(),
                8,
                ptr::null(),
                0,
                -1,
                0x10
            ),
            -1
        );
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises MCS timed `Condvar` waits across empty-timeout and concurrent sender wakeups.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` timed wait paths."
)]
fn cobol2023_mcs_timed_wait_and_wake_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    // SAFETY: Stack buffer `rx` remains valid for every C-ABI call.
    unsafe {
        let mut rx = [0_u8; 4];

        assert_eq!(
            coblang_rt_mcs_receive(
                b"WAIT_EMPTY".as_ptr(),
                10,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                5,
                0
            ),
            0
        );
        let sender = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(3));
            let _ignored = coblang_rt_mcs_send(
                b"WAIT_WAKE".as_ptr(),
                9,
                b"WAKE".as_ptr(),
                4,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                0,
            );
        });
        assert_eq!(
            coblang_rt_mcs_receive(
                b"WAIT_WAKE".as_ptr(),
                9,
                rx.as_mut_ptr(),
                4,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                250,
                0
            ),
            0
        );
        let _ignored = sender.join();
        assert_eq!(&rx, b"WAKE");
    }
    reset_cobol2023_runtime_state();
    core::hint::black_box(Ok(()))
}

/// Exercises all remaining pointer-validation, null-key, and omitted-payload branches in `comm_abi`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_comm_*` C-ABI null-pointer and omitted-payload branches."
)]
fn comm_abi_null_guards_and_omitted_payload_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let mut cd = [b' '; 87];
    let send_omitted = CommSendWireMeta {
        cd_dir: CommCdDirKind::Output,
        payload: CommSendPayloadPresence::Omitted,
        ind_mode: CommSendIndWireMode::StaticCode,
        dest_occurs: 1,
    }
    .encode();
    let send_present = CommSendWireMeta {
        cd_dir: CommCdDirKind::Output,
        payload: CommSendPayloadPresence::Present,
        ind_mode: CommSendIndWireMode::StaticCode,
        dest_occurs: 1,
    }
    .encode();

    // SAFETY: Stack `cd` buffer and intentional null pointer/positive-length guard arguments match C-ABI checks.
    unsafe {
        assert_eq!(
            coblang_rt_comm_toggle(0, ptr::null_mut(), 87, ptr::null(), 0),
            -1
        );
        assert_eq!(
            coblang_rt_comm_toggle(0, cd.as_mut_ptr(), 87, ptr::null(), 0),
            0
        );
        // Non-null `key_ptr` cannot fail `read_raw_slice`; check `read_raw_slice` only fails on null, so `key_ptr.is_null()` covers `None`.
        assert_eq!(
            coblang_rt_comm_send(send_omitted, ptr::null_mut(), 87, ptr::null(), 0, 0),
            -1
        );
        assert_eq!(
            coblang_rt_comm_send(send_present, cd.as_mut_ptr(), 87, ptr::null(), 4, 0),
            -1
        );
        assert_eq!(
            coblang_rt_comm_send(send_omitted, cd.as_mut_ptr(), 87, ptr::null(), 0, 1),
            0
        );
        assert_eq!(
            coblang_rt_comm_receive(0, ptr::null_mut(), 87, cd.as_mut_ptr(), 4),
            -1
        );
        assert_eq!(
            coblang_rt_comm_receive(0, cd.as_mut_ptr(), 87, ptr::null_mut(), 4),
            -1
        );
        assert_eq!(coblang_rt_comm_purge(0, ptr::null_mut(), 87), -1);
        assert_eq!(coblang_rt_comm_count(0, ptr::null_mut(), 87), -1);
    }
    core::hint::black_box(Ok(()))
}
