//! Integration tests closing remaining function, line, branch, and region gaps across Phase 6 and C-ABI modules.

#![deny(clippy::indexing_slicing)]

#[cfg(unix)]
use std::ffi::c_int;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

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
#[cfg(unix)]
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
#[cfg(unix)]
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

/// Process-wide mutex serializing stateful runtime tests in this binary.
static PHASE6_SUITE_LOCK: Mutex<()> = Mutex::new(());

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

/// Exercises `coblang_rt_async_probe_callee` across named, null, registered-ptr, raw-ptr, and invalid-ptr modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_async_probe_callee` C-ABI pointer resolution paths."
)]
fn cobol2023_async_probe_callee_all_modes_coverage() {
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
}

/// Exercises `coblang_rt_async_spawn_fn`, `coblang_rt_async_wait`, and `reset_cobol2023_runtime_state` across all slot states.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_async_spawn_fn` and `coblang_rt_async_wait` C-ABI functions."
)]
fn cobol2023_async_spawn_wait_and_reset_coverage() {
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
}

/// Exercises stateless MCS `SEND`/`RECEIVE` null guards, invalid tags, payload truncation, and empty queue polling.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` stateless C-ABI paths."
)]
fn cobol2023_mcs_stateless_guards_and_truncation_coverage() {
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
}

/// Exercises stateless MCS payload truncation, `ENDING` flag mismatch, and empty queue polling.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` stateless C-ABI paths."
)]
fn cobol2023_mcs_stateless_truncation_and_poll_coverage() {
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
}

/// Exercises `read_conv_handle_id` and `write_conv_handle_id` across alphanumeric, invalid-numeric, binary, bad-spec, and `Bit` specs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` conversation handle field codecs."
)]
fn cobol2023_mcs_handle_codecs_coverage() {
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
}

/// Exercises `read_conv_handle_id` and `write_conv_handle_id` over `Bit` and 4-byte raw conversation handles.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` conversation handle `Bit` codecs."
)]
fn cobol2023_mcs_bit_handle_codecs_coverage() {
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
}

/// Exercises MCS conversation error guards and `KEEPING`/`ENDING` conversation transitions on `SEND` and `RECEIVE`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` conversation lifecycle."
)]
fn cobol2023_mcs_conversation_lifecycle_coverage() {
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

/// Exercises MCS conversation `KEEPING` and `ENDING` handle lifecycle transitions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` conversation transitions."
)]
fn cobol2023_mcs_conversation_keeping_and_ending_coverage() {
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
}

/// Exercises MCS `SEND ... ENDING`, closed-conversation `RECEIVE` errors, and timed `Condvar` waits.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` `ENDING` and timed wait paths."
)]
fn cobol2023_mcs_send_ending_and_wait_timeout_coverage() {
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
}

/// Exercises MCS timed `Condvar` waits across empty-timeout and concurrent sender wakeups.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` timed wait paths."
)]
fn cobol2023_mcs_timed_wait_and_wake_coverage() {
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
}

/// Exercises all remaining pointer-validation, null-key, and omitted-payload branches in `comm_abi`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_comm_*` C-ABI null-pointer and omitted-payload branches."
)]
fn comm_abi_null_guards_and_omitted_payload_coverage() {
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
}

/// Exercises OO `FACTORY-OBJECT` (with and without `RETURNING`), `recv_kind == -1` handle checks, and diamond inheritance.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_m20_oo_*` C-ABI class registration and dispatch entrypoints."
)]
fn xml_json_oo_factory_object_and_diamond_typecheck_coverage() {
    let _g = lock_phase6_suite();
    // SAFETY: All class/method slices and 8-byte `RETURNING` buffers are valid stack allocations.
    unsafe {
        let p_a = b"UNREG_IFACE";
        let p_child = b"PARENT_A\0UNREG_IFACE";
        coblang_rt_m20_oo_reg_class(b"PARENT_A".as_ptr(), 8, p_a.as_ptr(), 11, ptr::null(), 0);
        coblang_rt_m20_oo_reg_class(
            b"DIAMOND_CHILD".as_ptr(),
            13,
            p_child.as_ptr(),
            20,
            ptr::null(),
            0,
        );

        let mut fac_bytes = [0_u8; 8];
        coblang_rt_m20_oo_begin_invoke(fac_bytes.as_mut_ptr(), 8);
        assert_eq!(
            coblang_rt_m20_oo_invoke(
                0,
                0,
                b"DIAMOND_CHILD".as_ptr(),
                13,
                b"FACTORY-OBJECT".as_ptr(),
                14
            ),
            0
        );
        let fac_h = i64::from_le_bytes(fac_bytes);
        assert_ne!(fac_h, 0);

        coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
        assert_eq!(
            coblang_rt_m20_oo_invoke(
                0,
                0,
                b"DIAMOND_CHILD".as_ptr(),
                13,
                b"FACTORY-OBJECT".as_ptr(),
                14
            ),
            0
        );

        let mut inst_bytes = [0_u8; 8];
        coblang_rt_m20_oo_begin_invoke(inst_bytes.as_mut_ptr(), 8);
        assert_eq!(
            coblang_rt_m20_oo_invoke(0, 0, b"DIAMOND_CHILD".as_ptr(), 13, b"NEW".as_ptr(), 3),
            0
        );
        let inst_h = i64::from_le_bytes(inst_bytes);
        assert_eq!(
            coblang_rt_m20_oo_invoke(-1, inst_h, b"UNREG_IFACE".as_ptr(), 11, b"".as_ptr(), 0),
            1
        );
        assert_eq!(
            coblang_rt_m20_oo_invoke(-1, inst_h, b"UNRELATED_CLS".as_ptr(), 13, b"".as_ptr(), 0),
            0
        );
    }
    reset_m20_state();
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

/// Exercises `coblang_rt_dyntbl_control` across `op 0`, `op 1`, and `op 5` null guards, OOM cap, and bound exceptions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_dyntbl_control` null guards and valid stack slots."
)]
fn m11_dyntbl_control_all_ops_and_bounds_coverage() {
    let _g = lock_phase6_suite();
    let mut h_slot: *mut u8 = ptr::null_mut();
    let mut cap_slot = [0_u8; 8];
    // SAFETY: Intentional null-guard calls pass null handle or null capacity pointers.
    unsafe {
        assert!(
            coblang_rt_dyntbl_control(
                0,
                ptr::null_mut(),
                cap_slot.as_mut_ptr(),
                0,
                0,
                ptr::null(),
                0
            )
            .is_null()
        );
        assert!(
            coblang_rt_dyntbl_control(0, &raw mut h_slot, ptr::null_mut(), 0, 0, ptr::null(), 0)
                .is_null()
        );
    }

    let op_init4 = 4_i64 << 8;
    assert!(dyntbl_call(op_init4, &mut h_slot, &mut cap_slot, 0, 0, None).is_null());

    let p2 = dyntbl_call(op_init4, &mut h_slot, &mut cap_slot, 0, 2, None);
    assert!(!p2.is_null());
    let huge_elem_set = (((1_i64 << 40) + 32) << 8) | 3;
    assert_eq!(
        dyntbl_call(huge_elem_set, &mut h_slot, &mut cap_slot, 1, 1, None),
        p2
    );

    let op_read4 = (4_i64 << 8) | 1;
    assert!(!dyntbl_call(op_read4, &mut h_slot, &mut cap_slot, 0, 2, None).is_null());
    assert!(!dyntbl_call(op_read4, &mut h_slot, &mut cap_slot, 9, 2, None).is_null());

    let op_free4 = (4_i64 << 8) | 5;
    assert!(dyntbl_call(op_free4, &mut h_slot, &mut cap_slot, 0, 0, None).is_null());
    cap_slot.copy_from_slice(&2_i64.to_ne_bytes());
    assert!(!dyntbl_call(op_read4, &mut h_slot, &mut cap_slot, 1, 0, None).is_null());
    cap_slot.copy_from_slice(&0_i64.to_ne_bytes());
    // Also exercise empty-queue `op 1` (`KEEPING`) second receive after `cobol2023_mcs_conversation_keeping_and_ending_coverage`:
    cob_tidy();
}

/// Exercises `coblang_rt_dyntbl_control` `op 2` (`write`), `op 3` (`SET`), and `op 6` (`whole-table`) resize and bound errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m11_dyntbl_control_write_set_and_whole_ops_coverage() {
    let _g = lock_phase6_suite();
    let mut h_slot: *mut u8 = ptr::null_mut();
    let mut cap_slot = [0_u8; 8];
    let op_init4 = 4_i64 << 8;
    let op_write4 = (4_i64 << 8) | 2;
    let bounds_1_to_3 = (3_i64 << 32) | 1;
    let _ignored = dyntbl_call(
        op_init4,
        &mut h_slot,
        &mut cap_slot,
        0,
        bounds_1_to_3,
        Some(b"XXXX"),
    );
    assert!(
        !dyntbl_call(
            op_write4,
            &mut h_slot,
            &mut cap_slot,
            0,
            bounds_1_to_3,
            None
        )
        .is_null()
    );
    assert!(!dyntbl_call(op_write4, &mut h_slot, &mut cap_slot, 1, 1, None).is_null());
    assert!(
        !dyntbl_call(
            op_write4,
            &mut h_slot,
            &mut cap_slot,
            5,
            bounds_1_to_3,
            None
        )
        .is_null()
    );

    let op_set4 = (4_i64 << 8) | 3;
    let bounds_2_to_4 = (4_i64 << 32) | 2;
    assert!(!dyntbl_call(op_set4, &mut h_slot, &mut cap_slot, 3, 2, None).is_null());
    assert!(!dyntbl_call(op_set4, &mut h_slot, &mut cap_slot, 1, bounds_2_to_4, None).is_null());
    assert!(!dyntbl_call(op_set4, &mut h_slot, &mut cap_slot, 8, bounds_2_to_4, None).is_null());

    let op_whole4 = (4_i64 << 8) | 6;
    assert!(!dyntbl_call(op_whole4, &mut h_slot, &mut cap_slot, 0, 0, None).is_null());
    assert!(
        !dyntbl_call(
            op_whole4,
            &mut h_slot,
            &mut cap_slot,
            8,
            bounds_1_to_3,
            Some(b"ZZZZ")
        )
        .is_null()
    );
    assert!(
        !dyntbl_call(
            op_whole4,
            &mut h_slot,
            &mut cap_slot,
            24,
            bounds_1_to_3,
            Some(b"ZZZZ")
        )
        .is_null()
    );
    cob_tidy();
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

/// Exercises `m12_abi` module-path fallbacks, invalid `COB_CURRENT_DATE`, and numeric intrinsic `i64_at` / domain error regions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m12_abi_module_path_and_numeric_overflow_coverage() {
    let _g = lock_phase6_suite();
    assert_eq!(resolve_module_path_from_arg0_with_cwd(None, None), None);
    assert_eq!(resolve_module_path_from_arg0_with_cwd(Some(""), None), None);
    assert_eq!(
        resolve_module_path_from_arg0_with_cwd(Some("/abs/mod"), None),
        Some(PathBuf::from("/abs/mod"))
    );
    assert_eq!(
        resolve_module_path_from_arg0_with_cwd(Some("rel/mod"), None),
        Some(PathBuf::from("/rel/mod"))
    );
    assert_eq!(
        resolve_module_path_from_arg0_with_cwd(Some("rel/mod"), Some(Path::new("/base"))),
        Some(PathBuf::from("/base/rel/mod"))
    );
    with_global_runtime(|rt| rt.initialize(vec![String::from("rel_prog")]));
    assert!(resolve_module_path_from_runtime_arg0().is_some());

    with_global_runtime(|rt| {
        rt.display_staging_mut().push_raw(b"COB_CURRENT_DATE");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
        );
        rt.display_staging_mut().push_raw(b"BOGUS_CLOCK");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
        );
    });
    eval_m12_num(IntrinsicId::SecondsPastMidnight, &[]);
    eval_m12_num(IntrinsicId::YearToYyyy, &["25"]);
    with_global_runtime(coblang_rt_core::CobolRuntimeContext::tidy);

    let huge = "99999999999999999999999999";
    for (id, args) in [
        (IntrinsicId::DateOfInteger, [huge].as_slice()),
        (IntrinsicId::IntegerOfDay, [huge].as_slice()),
        (IntrinsicId::DayOfInteger, [huge].as_slice()),
        (IntrinsicId::YearToYyyy, [huge].as_slice()),
        (IntrinsicId::YearToYyyy, ["25", huge].as_slice()),
        (IntrinsicId::YearToYyyy, ["25", "0", huge].as_slice()),
        (IntrinsicId::YearToYyyy, ["-5", "0", "2026"].as_slice()),
        (IntrinsicId::DateToYyyymmdd, ["-5", "0", "2026"].as_slice()),
        (IntrinsicId::DayToYyyyddd, ["-5", "0", "2026"].as_slice()),
        (IntrinsicId::CombinedDatetime, [huge, "0"].as_slice()),
        (IntrinsicId::TestDateYyyymmdd, [huge].as_slice()),
        (IntrinsicId::TestDayYyyyddd, [huge].as_slice()),
    ] {
        eval_m12_num(id, args);
    }
    let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::ByteLength.to_abi_code()), 0);
    let _ignored = coblang_rt_m12_push_omitted_arg();
    let _ignored = coblang_rt_m12_eval_to_dec();
    with_global_runtime(|rt| {
        let _ignored = rt.decimal_stack_mut().pop_decimal();
    });
}

/// Exercises `m12_abi` `Utf8FixedChars` staging and byte-returning intrinsic `i64_at`/`usize_at` overflow error regions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_m12_push_bytes_arg` and `coblang_rt_m12_eval_bytes`."
)]
fn m12_abi_utf8fixed_and_bytes_overflow_coverage() {
    let _g = lock_phase6_suite();
    let huge = "99999999999999999999999999";
    // SAFETY: All byte slices and output slots `(out_p, out_l)` are valid stack variables.
    unsafe {
        let mut out_p: *const u8 = ptr::null();
        let mut out_l = 0_i64;
        for id in [IntrinsicId::Upos, IntrinsicId::Uwidth] {
            let _ignored = coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
            let _ignored = coblang_rt_m12_push_bytes_arg(b"ABCD".as_ptr(), 4, -3);
            push_m12_dec(huge);
            let _ignored = coblang_rt_m12_eval_to_dec();
            with_global_runtime(|rt| {
                let _ignored = rt.decimal_stack_mut().pop_decimal();
            });
        }
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::LowerCase.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"ABC ".as_ptr(), 4, -3);
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        for (id, prefix_bytes, decs) in [
            (
                IntrinsicId::ContentOf,
                [b"hi".as_slice()].as_slice(),
                [huge].as_slice(),
            ),
            (IntrinsicId::Char, &[], [huge].as_slice()),
            (IntrinsicId::CharNational, &[], [huge].as_slice()),
            (
                IntrinsicId::BaseConvert,
                [b"10".as_slice()].as_slice(),
                [huge, "10"].as_slice(),
            ),
            (
                IntrinsicId::BaseConvert,
                [b"10".as_slice()].as_slice(),
                ["10", huge].as_slice(),
            ),
            (IntrinsicId::BooleanOfInteger, &[], ["1", "-1"].as_slice()),
            (
                IntrinsicId::StandardCompare,
                [b"a".as_slice(), b"b".as_slice(), b"NATIVE".as_slice()].as_slice(),
                [huge].as_slice(),
            ),
            (
                IntrinsicId::FormattedTime,
                [b"hh:mm:ss".as_slice()].as_slice(),
                ["0", huge].as_slice(),
            ),
            (
                IntrinsicId::FormattedDatetime,
                [b"YYYY-MM-DDThh:mm:ss".as_slice()].as_slice(),
                [huge, "0"].as_slice(),
            ),
            (
                IntrinsicId::Usubstr,
                [b"abc".as_slice()].as_slice(),
                ["-1", "1"].as_slice(),
            ),
            (
                IntrinsicId::Usubstr,
                [b"abc".as_slice()].as_slice(),
                ["1", "-1"].as_slice(),
            ),
        ] {
            let _ignored = coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
            for b in prefix_bytes {
                let _ignored = coblang_rt_m12_push_bytes_arg(b.as_ptr(), b.len(), -3);
            }
            for &d in decs {
                push_m12_dec(d);
            }
            let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);
        }
    }
}

/// Exercises `m13_abi` `coblang_rt_m13_propagate_raising` empty-record path, `format_sigterm_termination_report`, and `SIGTERM` exit.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_m13_debug_prepare` and forked `handle_sigterm_request_in_continue_after`."
)]
fn m13_sigterm_report_and_propagate_raising_coverage() {
    let _g = lock_phase6_suite();
    let _ignored = coblang_rt_m13_clear_last_exception();
    assert_eq!(coblang_rt_m13_propagate_raising(0, 0), -2);

    // Empty dump stack + `COB_STACKTRACE=0`:
    assert!(format_sigterm_termination_report("CONTINUE AFTER").contains("SIGTERM"));
    with_global_runtime(|rt| {
        rt.display_staging_mut().push_raw(b"COB_STACKTRACE");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentName,
        );
        rt.display_staging_mut().push_raw(b"0");
        rt.flush_display_to_env_target(
            coblang_rt_core::accept_env::EnvDisplayTarget::EnvironmentValue,
        );
    });
    assert!(format_sigterm_termination_report("CONTINUE AFTER").contains("SIGTERM"));
    with_global_runtime(coblang_rt_core::CobolRuntimeContext::tidy);

    PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    register_host_env_lookup(Some(lookup_phase6_env));
    set_phase6_env("COB_STACKTRACE", Some("1"));

    // Push a dump module frame (`0x109`) with line 0 first, then valid location (`0x10A`), exercising all `started_by` variants:
    let mod_src = b"MAIN\tprog.cob";
    let proc_verb = b"MAIN-PARA\tDISPLAY";
    // SAFETY: Static byte slices are valid for `coblang_rt_m13_debug_prepare`.
    unsafe {
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            0,
            mod_src.as_ptr(),
            mod_src.len(),
            0x109,
            0,
            0,
            0,
            ptr::null(),
            0,
        );
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            0,
            b"MAIN\t".as_ptr(),
            5,
            0x10A,
            0,
            0,
            0,
            ptr::null(),
            0,
        );
        let _ignored = format_sigterm_termination_report("");
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            42,
            mod_src.as_ptr(),
            mod_src.len(),
            0x10A,
            0,
            0,
            0,
            proc_verb.as_ptr(),
            proc_verb.len(),
        );
    }
    with_global_runtime(|rt| rt.initialize(Vec::new()));
    assert!(format_sigterm_termination_report("CONTINUE AFTER").contains("prog.cob:42:"));
    for arg0 in [
        "",
        "custom_bin",
        "/tmp/prog",
        r"C:\dir\prog",
        "/tmp/prog.exe",
        r"C:\dir\prog.exe",
    ] {
        with_global_runtime(|rt| {
            rt.initialize(vec![String::from(arg0), String::from("--flag")]);
        });
        let rep = format_sigterm_termination_report("CONTINUE AFTER");
        assert!(rep.contains("termination (signal SIGTERM)"));
    }

    set_phase6_env("COB_SIGNAL_REGIME", Some("2"));
    handle_sigterm_request_in_continue_after();
    set_phase6_env("COB_SIGNAL_REGIME", None);
    register_host_env_lookup(None);
    reset_m13_state();
}

/// Exercises forked `handle_sigterm_request_in_continue_after` exit (`143`) and `MemoryVfs` signal/exception checks.
///
/// # Panics
///
/// Panics if the forked child does not exit with status `143`.
#[test]
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Forks an isolated child process to verify `SIGTERM` status `143` exit."
)]
fn m13_sigterm_forked_continue_after_exit_coverage() {
    let _g = lock_phase6_suite();
    PHASE6_ENV_MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    register_host_env_lookup(Some(lookup_phase6_env));

    #[cfg(unix)]
    // SAFETY: `fork()` + `waitpid()` isolates child `exit_process_flushing_coverage(143)` and `raise(SIGSEGV)`.
    unsafe {
        let pid = fork();
        if pid == 0 {
            set_phase6_env("COB_SIGNAL_REGIME", Some("0"));
            set_force_memory_vfs_mode(true);
            with_c_abi_state(|st| st.install_signal_regime_handlers(true));
            cob_enter_exception_check(ptr::null_mut(), None);
            let rc_based = coblang_rt_check_based(
                ptr::null(),
                b"p.cob:9".as_ptr(),
                7,
                b"ROOT".as_ptr(),
                4,
                b"ITEM".as_ptr(),
                4,
            );
            let _ignored = cob_finish_exception_check(rc_based);
            set_force_memory_vfs_mode(false);
            set_phase6_env("COB_SIGNAL_REGIME", None);
            handle_sigterm_request_in_continue_after();
        }
        assert!(pid > 0);
        let mut status: c_int = 0;
        let _ignored = waitpid(pid, &raw mut status, 0);
        assert_eq!((status >> 8) & 0xFF, 143);
    }

    register_host_env_lookup(None);
    reset_m13_state();
}

/// Exercises WASM polling `cob_enter_exception_check`, `record_exception_check_diag_text`, `posix_exit`, misaligned live symbols, and VFILE `CALL`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `cob_enter_exception_check`, `cob_call_checked_inner`, and live symbol wire table registration."
)]
fn lifecycle_wasm_polling_exception_check_and_vfile_call_coverage() {
    let _g = lock_phase6_suite();
    register_in_binary_module(
        "STOP_RUN_SUB_P6",
        ResolvedEntrySymbol::from_fn(callee_triggers_stop_run),
    );
    set_force_memory_vfs_mode(true);

    // SAFETY: All pointers and C strings passed to `cob_enter_exception_check` and `cob_call_checked_inner` are valid.
    unsafe {
        // 1. Missing module under WASM polling guard:
        cob_enter_exception_check(ptr::null_mut(), None);
        assert_eq!(
            cob_call_checked_inner(c"MISSING_P6_MOD_999".as_ptr(), 0, ptr::null()),
            -1
        );
        assert_eq!(cob_finish_exception_check(-1), -1);

        // 2. `record_exception_check_diag_text` + `cob_sig_handler(11)` + `posix_exit` + `cob_stop_run` under pending jump:
        cob_enter_exception_check(ptr::null_mut(), None);
        record_exception_check_diag_text(
            "plain line\nlibcob: error: \nlibcob: error: first\nlibcob: p.cob:2: error: second\n",
        );
        record_exception_check_diag_text("no prefix");
        cob_sig_handler(11);
        assert!(has_pending_wasm_exception_jump());
        try_intercept_stop_run_or_fatal(Some(1));
        posix_exit(9);
        cob_stop_run(9);
        assert_eq!(cob_finish_exception_check(0), -3);

        // 3. Non-null `jmp_env` with `jmp_fn == None` under WASM polling guard + fatal exception intercept:
        let mut dummy_env = 0_usize;
        cob_enter_exception_check((&raw mut dummy_env).cast(), None);
        let _ignored = coblang_rt_m13_raise(
            i32::from(ExceptionCode::EcDataPtrNull.to_abi_id()),
            ptr::null(),
            0,
            ptr::null(),
            0,
        );
        try_intercept_stop_run_or_fatal(None);
        assert!(has_pending_wasm_exception_jump());
        assert_eq!(cob_finish_exception_check(0), -1);

        // 4. `cob_call_checked_inner` where callee invokes `cob_stop_run(7)`:
        cob_enter_exception_check(ptr::null_mut(), None);
        assert_eq!(
            cob_call_checked_inner(c"STOP_RUN_SUB_P6".as_ptr(), 0, ptr::null()),
            0
        );
        assert_eq!(cob_finish_exception_check(0), 1);
    }
    set_force_memory_vfs_mode(false);

    // 5. Misaligned `root_kind = 1` live symbol (`base_addr = 3`) + `CBL_CLOSE_VFILE` via `coblang_rt_call_invoke`:
    let addrs = [3_u64];
    let wire = "MOD_MIS\nMIS_SYM\t\t1\t0\t0\t4\t-1\t\t16\t0\t0\t0\n";
    // SAFETY: Packet matches selector `-8`, and `CBL_CLOSE_VFILE` call args are valid.
    unsafe {
        let mut pkt: [u64; 4] = [
            wire.as_ptr().addr() as u64,
            wire.len() as u64,
            addrs.as_ptr().addr() as u64,
            1,
        ];
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), pkt.as_mut_ptr());
        assert_eq!(lookup_live_symbol_name_by_addr(0x4000, 4), None);

        let mut rc_out = 0_i32;
        let pair_words = [0_u64, 4_u64];
        assert_eq!(
            coblang_rt_call_invoke(
                c"MAIN".as_ptr(),
                b"CBL_CLOSE_VFILE".as_ptr(),
                15,
                0,
                1,
                pair_words.as_ptr(),
                &raw mut rc_out
            ),
            0
        );
    }
    cob_tidy();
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

/// Exercises `active_path_or_empty`, `coblang_rt_tx_enroll_*`, `try_dispatch_vfile_from_call_invoke`, `EXTFH` bad-header fallback, and `MemoryVfs` tx I/O.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_tx_enroll_*` and `EXTFH` malformed header fallback."
)]
fn fileio_tx_enroll_vfile_dispatch_extfh_and_vfs_tx_coverage() {
    let _g = lock_phase6_suite();
    assert_eq!(active_path_or_empty(None), Path::new(""));
    assert_eq!(active_path_or_empty(Some(Path::new("x"))), Path::new("x"));

    for verb in [
        "CBL_OPEN_VFILE",
        "CBL_WRITE_VFILE",
        "CBL_READ_VFILE",
        "CBL_GC_WRITE_VFILE64",
        "CBL_GC_READ_VFILE64",
        "CBL_CLOSE_VFILE",
    ] {
        assert!(try_dispatch_vfile_from_call_invoke(verb, &[0]).is_some());
    }

    // SAFETY: Valid stack buffers and intentional null/zero-length guard checks.
    unsafe {
        coblang_rt_tx_enroll_file(ptr::null(), 4, ptr::null_mut());
        coblang_rt_tx_enroll_file(b"   ".as_ptr(), 3, ptr::null_mut());
        coblang_rt_tx_enroll_file(b"F_NO_ST".as_ptr(), 7, ptr::null_mut());

        let mut ws = *b"INIT";
        coblang_rt_tx_enroll_ws(ptr::null_mut(), 4);
        coblang_rt_tx_enroll_ws(ws.as_mut_ptr(), 0);
        coblang_rt_tx_enroll_ws(ws.as_mut_ptr(), 4);
        ws = *b"NEXT";
        coblang_rt_tx_enroll_ws(ws.as_mut_ptr(), 4);

        let mut bogus_fcd = [0_u8; 256];
        assert_eq!(EXTFH([0xFA, 0x01].as_ptr(), bogus_fcd.as_mut_ptr()), 0);
        assert_eq!(bogus_fcd.get(..2), Some([b'9', 141].as_slice()));
    }
    cob_tidy();

    // `MemoryVfs` transactional ISAM & Sequential coverage (missing INPUT open, RemoveNewFile rollback, and commit flush failure):
    coblang_rt_vfs_reset();
    set_force_memory_vfs_mode(true);
    let mut st = [0_u8; 2];
    let w_miss = make_tx_wire_spec(
        (701, 0),
        "VFS_MISS_IX",
        HirFileOrganization::Indexed,
        Path::new("miss_vfs.idx"),
    );
    let _ignored = file_open(
        Some(&w_miss),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        INLINE_FLAG_HAS_ON,
    );
    assert_eq!(&st, b"35");

    let w_seq = make_tx_wire_spec(
        (702, 0),
        "VFS_NEW_SEQ",
        HirFileOrganization::Sequential,
        Path::new("new_vfs.seq"),
    );
    let _ignored = file_open(Some(&w_seq), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"REC00001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    let w_ix = make_tx_wire_spec(
        (703, 0),
        "VFS_ANC_IX",
        HirFileOrganization::Indexed,
        Path::new("anc_tx/f.idx"),
    );
    let _ignored = file_open(Some(&w_ix), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_ix),
        Some(b"K001DATA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    // Unlink `anc_tx/f.idx` and mount regular file `anc_tx` so `flush_connector_buffers` fails during `CBL_OC_COMMIT`:
    // SAFETY: Static byte slices are valid for `coblang_rt_vfs_*`.
    unsafe {
        let _ignored = coblang_rt_vfs_unlink(b"anc_tx/f.idx".as_ptr(), 12);
        let _ignored = coblang_rt::rt_pal::rt_fs_remove_dir(Path::new("anc_tx"));
        let _ignored = coblang_rt_vfs_mount_file(b"anc_tx".as_ptr(), 6, b"x".as_ptr(), 1);
    }
    assert_eq!(CBL_OC_COMMIT(), 0);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    cob_tidy();
}

/// Exercises native multi-connector `COMMIT` WAL checkpoint failure (`!wal_ok`) and `ROLLBACK` truncation failure (`30`).
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Registers `FILE STATUS` buffers via `coblang_rt_tx_enroll_file`."
)]
fn fileio_native_commit_and_rollback_error_propagation_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let dir = make_phase6_dir("tx_errors")?;
    let (mut st_a, mut st_b) = (*b"00", *b"00");

    // 1. Two open `Indexed` connectors whose `.wal` sidecars are replaced by directories before `CBL_OC_COMMIT()`:
    let p_ix_a = dir.join("ix_a.dat");
    let p_ix_b = dir.join("ix_b.dat");
    let w_ix_a = make_tx_wire_spec((710, 0), "TX_IX_A", HirFileOrganization::Indexed, &p_ix_a);
    let w_ix_b = make_tx_wire_spec((711, 0), "TX_IX_B", HirFileOrganization::Indexed, &p_ix_b);
    // SAFETY: Stack 2-byte status slots remain live until `cob_tidy()` clears `TX_APPLY_SCOPE`.
    unsafe {
        coblang_rt_tx_enroll_file(b"TX_IX_A".as_ptr(), 7, st_a.as_mut_ptr());
        coblang_rt_tx_enroll_file(b"TX_IX_B".as_ptr(), 7, st_b.as_mut_ptr());
    }
    let _ignored = file_open(
        Some(&w_ix_a),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix_a),
        Some(b"K001AAAA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_open(
        Some(&w_ix_b),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_b),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix_b),
        Some(b"K001BBBB"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_b),
        0,
    );

    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_write(
        Some(&w_ix_a),
        Some(b"K002AAAA"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix_b),
        Some(b"K002BBBB"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_b),
        0,
    );
    for base in [&p_ix_a, &p_ix_b] {
        let wal_p = PathBuf::from(format!("{}.wal", base.to_string_lossy()));
        let _ignored = fs::remove_file(&wal_p);
        fs::create_dir_all(wal_p.join("keep"))?;
    }
    assert_eq!(CBL_OC_COMMIT(), 30);
    assert_eq!(&st_a, b"30");
    let _ignored = file_close(Some(&w_ix_a), 0, Some(&mut st_a), 0);
    let _ignored = file_close(Some(&w_ix_b), 0, Some(&mut st_b), 0);
    cob_tidy();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `CBL_OC_ROLLBACK` error propagation (`30`) when `Sequential` `EXTEND` backing files are obstructed.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Registers `FILE STATUS` buffers via `coblang_rt_tx_enroll_file`."
)]
fn fileio_native_rollback_error_propagation_coverage() -> Result<()> {
    let _g = lock_phase6_suite();
    let dir = make_phase6_dir("tx_rb_errors")?;
    let (mut st_a, mut st_b) = (*b"00", *b"00");

    // 2. Two `Sequential` `EXTEND` connectors whose backing files are replaced by directories before `CBL_OC_ROLLBACK()`:
    let p_sq_a = dir.join("sq_a.dat");
    let p_sq_b = dir.join("sq_b.dat");
    fs::write(&p_sq_a, b"BASE0001")?;
    fs::write(&p_sq_b, b"BASE0002")?;
    let w_sq_a = make_tx_wire_spec(
        (712, 0),
        "TX_SQ_A",
        HirFileOrganization::Sequential,
        &p_sq_a,
    );
    let w_sq_b = make_tx_wire_spec(
        (713, 0),
        "TX_SQ_B",
        HirFileOrganization::Sequential,
        &p_sq_b,
    );
    // SAFETY: Stack 2-byte status slots remain live until `cob_tidy()`.
    unsafe {
        coblang_rt_tx_enroll_file(b"TX_SQ_A".as_ptr(), 7, st_a.as_mut_ptr());
        coblang_rt_tx_enroll_file(b"TX_SQ_B".as_ptr(), 7, st_b.as_mut_ptr());
    }
    let _ignored = file_open(
        Some(&w_sq_a),
        None,
        (3, 0),
        (0, 0, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_write(
        Some(&w_sq_a),
        Some(b"EXTD0001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_a),
        0,
    );
    let _ignored = file_close(Some(&w_sq_a), 0, Some(&mut st_a), 0);
    let _ignored = file_open(
        Some(&w_sq_b),
        None,
        (3, 0),
        (0, 0, 0, 0),
        Some(&mut st_b),
        0,
    );
    let _ignored = file_write(
        Some(&w_sq_b),
        Some(b"EXTD0002"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_b),
        0,
    );
    let _ignored = file_close(Some(&w_sq_b), 0, Some(&mut st_b), 0);

    for p in [&p_sq_a, &p_sq_b] {
        let _ignored = fs::remove_file(p);
        fs::create_dir_all(p.join("keep"))?;
    }
    assert_eq!(CBL_OC_ROLLBACK(), 30);
    assert_eq!(&st_a, b"30");

    cob_tidy();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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

/// Covers `cob_lifecycle_abi` (`L2481`, `L2714`, `L7824`), `field_abi` ISO `dec_binop` tags, `m12_abi` `Utf8FixedChars`, `m13_abi` permitted `RAISING`, and `xml_json_oo_abi` `MCS-STATUS` / `EXCEPTION-OBJECT`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI entrypoints across lifecycle, field, m12, m13, and m20 modules."
)]
fn rt_abi_lifecycle_field_m12_m13_and_m20_region_closure() {
    use coblang_rt::{
        coblang_rt_dec_begin, coblang_rt_dec_binop, coblang_rt_dec_push_ascii,
        coblang_rt_register_static_entry,
        xml_json_oo_abi::{M20_REG_MCS_STATUS, coblang_rt_m20_reg_len, coblang_rt_m20_reg_ptr},
    };

    let _g = lock_phase6_suite();
    set_force_memory_vfs_mode(false);
    let mut dummy_env = 0_u64;
    let env_ptr = (&raw mut dummy_env).cast::<core::ffi::c_void>();
    // SAFETY: `env_ptr` points to a live stack variable cleared by `cob_finish_exception_check`.
    unsafe {
        cob_enter_exception_check(env_ptr, None);
        record_exception_check_diag_text("libcob: error: probe_diag\n");
        let _ignored = cob_finish_exception_check(0);

        set_force_memory_vfs_mode(true);
        cob_enter_exception_check(ptr::null_mut(), None);
        cob_enter_exception_check(env_ptr, Some(noop_siglongjmp_bridge));
        try_intercept_stop_run_or_fatal(Some(0));
        let _ignored = cob_finish_exception_check(0);
        set_force_memory_vfs_mode(false);

        let reg_name = b"STATIC_F16_ALIAS\t16";
        coblang_rt_register_static_entry(
            reg_name.as_ptr(),
            reg_name.len(),
            Some(async_callee_ok),
            Some(sample_flag16_thunk),
            None,
        );

        for iso_tag in [1_i32, 2, 3] {
            coblang_rt_dec_begin();
            assert_eq!(coblang_rt_dec_push_ascii(b"8".as_ptr(), 1), 0);
            assert_eq!(coblang_rt_dec_push_ascii(b"2".as_ptr(), 1), 0);
            assert_eq!(coblang_rt_dec_binop(iso_tag << 8), 0);
        }

        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Length.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"xy      ".as_ptr(), 8, -2);
        assert_eq!(coblang_rt_m12_eval_to_dec(), 0);
        assert_eq!(
            with_global_runtime(|rt| rt.decimal_stack_mut().pop_decimal()).ok(),
            Some(FixedDecimal::from_i64(2))
        );

        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Ulength.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"xy      ".as_ptr(), 8, -2);
        assert_eq!(coblang_rt_m12_eval_to_dec(), 0);
        let _ignored = with_global_runtime(|rt| rt.decimal_stack_mut().pop_decimal());

        let ec_id = i32::from(ExceptionCode::EcDataConversion.to_abi_id());
        let _ignored = coblang_rt_m13_raise(ec_id, b"p.cob:4".as_ptr(), 7, b"MOVE".as_ptr(), 4);
        assert_eq!(coblang_rt_m13_propagate_raising(ec_id, 1), -2);

        assert!(!coblang_rt_m20_reg_ptr(M20_REG_MCS_STATUS).is_null());
        assert_eq!(coblang_rt_m20_reg_len(M20_REG_MCS_STATUS), 2);
        assert_eq!(
            coblang_rt_m20_oo_invoke(-1, 0, b"CLS".as_ptr(), 3, b"M".as_ptr(), 1),
            0
        );
    }
    reset_m12_state();
    reset_m13_state();
    reset_m20_state();
    cob_tidy();
}

/// Covers `comm_abi` valid-buffer `ENABLE`/`SEND`/`COUNT`/`RECEIVE`/`PURGE` paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_comm_*` C-ABI entrypoints."
)]
fn rt_abi_comm_valid_buffers_closure() {
    let _g = lock_phase6_suite();
    let send_present = CommSendWireMeta {
        cd_dir: CommCdDirKind::Output,
        payload: CommSendPayloadPresence::Present,
        ind_mode: CommSendIndWireMode::StaticCode,
        dest_occurs: 1,
    }
    .encode();

    // SAFETY: All stack buffers outlive their individual synchronous C-ABI calls.
    unsafe {
        let mut cd_out = [b' '; 99];
        cd_out
            .get_mut(..2)
            .unwrap_or(&mut [])
            .copy_from_slice(b"Q1");
        let mut cd_in = [b' '; 87];
        cd_in.get_mut(..2).unwrap_or(&mut []).copy_from_slice(b"Q1");
        assert_eq!(
            coblang_rt_comm_toggle(0, cd_in.as_mut_ptr(), 87, b"KEY1".as_ptr(), 4),
            0
        );
        assert_eq!(
            coblang_rt_comm_send(
                send_present,
                cd_out.as_mut_ptr(),
                99,
                b"PING".as_ptr(),
                4,
                1
            ),
            0
        );
        assert_eq!(coblang_rt_comm_count(0, cd_in.as_mut_ptr(), 87), 0);
        let mut into_buf = [0_u8; 4];
        let _ignored = coblang_rt_comm_receive(0, cd_in.as_mut_ptr(), 87, into_buf.as_mut_ptr(), 4);
        assert_eq!(coblang_rt_comm_purge(0, cd_in.as_mut_ptr(), 87), 0);
    }
    cob_tidy();
}

/// Covers `cobol2023_abi` MCS handle codecs, typed destination `RECEIVE`, and open-conversation `NO WAIT` polling.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_mcs_send` and `coblang_rt_mcs_receive` C-ABI entrypoints."
)]
fn rt_abi_mcs_edge_branches_closure() {
    let _g = lock_phase6_suite();
    reset_cobol2023_runtime_state();
    let alpha4_spec = encode_ty_spec(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    // SAFETY: All stack buffers outlive their individual synchronous C-ABI calls.
    unsafe {
        let (np, nmut) = (ptr::null(), ptr::null_mut());
        assert_eq!(
            coblang_rt_mcs_send(np, 0, b"X".as_ptr(), 1, nmut, 0, np, 0, 0),
            -1
        );
        let mut h_open = 0_u64.to_ne_bytes();
        assert_eq!(
            coblang_rt_mcs_send(
                b"EP_OP".as_ptr(),
                5,
                b"MSG1".as_ptr(),
                4,
                h_open.as_mut_ptr(),
                8,
                np,
                0,
                1
            ),
            0
        );
        let mut rcv_typed = [b' '; 4];
        assert_eq!(
            coblang_rt_mcs_receive(
                b"EP_OP".as_ptr(),
                5,
                rcv_typed.as_mut_ptr(),
                4,
                alpha4_spec.as_ptr(),
                alpha4_spec.len(),
                nmut,
                0,
                np,
                0,
                -1,
                0
            ),
            0
        );
        assert_eq!(&rcv_typed, b"MSG1");
        assert_eq!(
            coblang_rt_mcs_receive(
                np,
                0,
                rcv_typed.as_mut_ptr(),
                4,
                np,
                0,
                h_open.as_mut_ptr(),
                8,
                np,
                0,
                -1,
                0
            ),
            0
        );
        let mut h_ascii = *b"       0";
        let _ignored = coblang_rt_mcs_send(
            b"EP_AS".as_ptr(),
            5,
            b"Y".as_ptr(),
            1,
            h_ascii.as_mut_ptr(),
            8,
            np,
            0,
            0,
        );
        let mut h_short = [0_u8; 4];
        let _ignored = coblang_rt_mcs_send(
            b"EP_SH".as_ptr(),
            5,
            b"Z".as_ptr(),
            1,
            h_short.as_mut_ptr(),
            4,
            np,
            0,
            1,
        );
    }
    reset_cobol2023_runtime_state();
    cob_tidy();
}

/// Covers `m11_abi` dynamic table valid read, bounded auto-expand write, prototype shrink, and step-up resize.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_dyntbl_control` C-ABI entrypoint."
)]
fn rt_abi_dyntbl_region_closure() {
    let _g = lock_phase6_suite();
    let mut tbl_ptr: *mut u8 = ptr::null_mut();
    let mut tbl_cap = 0_i64;
    let cap_u8 = (&raw mut tbl_cap).cast::<u8>();
    let bounds = (4_i64 << 32) | 1;
    let proto = b"INIT";
    // SAFETY: `tbl_ptr`, `tbl_cap`, and `proto` remain valid for all `coblang_rt_dyntbl_control` calls through `op = 5` free.
    unsafe {
        let _ignored = coblang_rt_dyntbl_control(
            4 << 8,
            &raw mut tbl_ptr,
            cap_u8,
            0,
            bounds,
            proto.as_ptr(),
            4,
        );
        assert!(
            !coblang_rt_dyntbl_control(
                (4 << 8) | 1,
                &raw mut tbl_ptr,
                cap_u8,
                1,
                bounds,
                proto.as_ptr(),
                4
            )
            .is_null()
        );
        assert!(
            !coblang_rt_dyntbl_control(
                (4 << 8) | 2,
                &raw mut tbl_ptr,
                cap_u8,
                3,
                bounds,
                proto.as_ptr(),
                4
            )
            .is_null()
        );
        let _ignored = coblang_rt_dyntbl_control(
            (4 << 8) | 3,
            &raw mut tbl_ptr,
            cap_u8,
            2,
            bounds,
            proto.as_ptr(),
            4,
        );
        let _ignored = coblang_rt_dyntbl_control(
            (4 << 8) | 4,
            &raw mut tbl_ptr,
            cap_u8,
            1,
            bounds,
            proto.as_ptr(),
            4,
        );
        let _ignored =
            coblang_rt_dyntbl_control((4 << 8) | 5, &raw mut tbl_ptr, cap_u8, 0, 0, ptr::null(), 0);
    }
    cob_tidy();
}

/// Covers `fileio_abi` ISO-2023 `APPLY COMMIT` scoping, `Cobol74` status mapping, `MemoryVfs` missing WAL replay, and broken-FIFO `COMMIT` flush failure.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory or file setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_tx_begin_apply_scope`, `coblang_rt_tx_enroll_*`, and POSIX `mkfifo`/`signal`."
)]
fn rt_abi_fileio_apply_commit_cobol74_and_fifo_flush_closure() -> Result<()> {
    use coblang_rt::coblang_rt_tx_begin_apply_scope;

    let _g = lock_phase6_suite();
    let dir = make_phase6_dir("apply_commit_c74")?;
    let (mut st_in, mut st_out) = (*b"00", *b"00");
    let mut ws_item = *b"ORIG";
    let w_allow = make_tx_wire_spec(
        (720, 0),
        "TX_ALLOW_F",
        HirFileOrganization::Sequential,
        &dir.join("allow.seq"),
    );
    let w_excl = make_tx_wire_spec(
        (721, 0),
        "TX_EXCL_F",
        HirFileOrganization::Sequential,
        &dir.join("excl.seq"),
    );
    // SAFETY: `ws_item` and `st_in` remain live on the stack until `cob_tidy()` clears `TX_APPLY_SCOPE`.
    unsafe {
        coblang_rt_tx_begin_apply_scope();
        coblang_rt_tx_enroll_ws(ws_item.as_mut_ptr(), 4);
        coblang_rt_tx_enroll_file(b"TX_ALLOW_F".as_ptr(), 10, st_in.as_mut_ptr());
    }
    let _ignored = file_open(
        Some(&w_allow),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_in),
        0,
    );
    let _ignored = file_open(
        Some(&w_excl),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st_out),
        0,
    );
    let _ignored = file_write(
        Some(&w_allow),
        Some(b"REC_A001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_in),
        0,
    );
    let _ignored = file_write(
        Some(&w_excl),
        Some(b"REC_E001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_out),
        0,
    );
    ws_item.copy_from_slice(b"CMTD");
    assert_eq!(CBL_OC_COMMIT(), 0);
    ws_item.copy_from_slice(b"UNCM");
    let _ignored = file_write(
        Some(&w_allow),
        Some(b"REC_A002"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st_in),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    assert_eq!(&ws_item, b"CMTD");
    cob_tidy();

    exercise_cobol74_vfs_wal_and_fifo_commit_fault(&dir)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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
    Ok(())
}

/// Covers `rt_pal` (`has_host_filesystem` and native `RtStdin::read`), `screen_abi` (`poll_stdin_byte` `< 0` timeout), and `wasm_host_abi` shared flocks.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory or `/dev/null` open fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rt_abi_pal_screen_poll_and_wasm_shared_flock_closure() -> Result<()> {
    use coblang_rt::{
        rt_pal::has_host_filesystem,
        wasm_host_abi::{
            acquire_wasm_fs_flock_in, release_wasm_fs_flock_in, release_wasm_fs_record_lock_in,
            try_acquire_wasm_fs_record_lock_in,
        },
    };

    let _g = lock_phase6_suite();
    set_force_memory_vfs_mode(false);
    set_virtual_stdio_enabled(false);
    assert!(has_host_filesystem());

    let dir = make_phase6_dir("wasm_sh_flocks")?;
    assert!(try_acquire_wasm_fs_record_lock_in(
        &dir,
        Path::new("r.dat"),
        0,
        true
    ));
    let t1 = acquire_wasm_fs_flock_in(&dir, "shared_key", false);
    let t2 = acquire_wasm_fs_flock_in(&dir, "shared_key", false);
    assert!(t1.is_some() && t2.is_some());
    release_wasm_fs_record_lock_in(&dir, Path::new("r.dat"), 0);
    if let Some(tok1) = t1 {
        release_wasm_fs_flock_in(&dir, tok1);
    }
    if let Some(tok2) = t2 {
        release_wasm_fs_flock_in(&dir, tok2);
    }
    let _ignored = fs::remove_dir_all(&dir);

    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "Uses POSIX `pipe`, `dup`, `dup2`, `write`, and `close` to exercise non-blocking fd reads."
    )]
    {
        use coblang_rt::{rt_pal::rt_stdin, screen_abi::poll_stdin_byte};
        use std::collections::VecDeque;
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` spans 2 writable `c_int` slots; we write 1 byte, close write end, read 1 byte, and close read end.
        let rfd = unsafe {
            assert_eq!(pipe(fds.as_mut_ptr()), 0);
            let [r, w] = fds;
            let b = b'K';
            assert_eq!(write(w, (&raw const b).cast(), 1), 1);
            let _ignored = close(w);
            r
        };
        let mut lookahead = VecDeque::new();
        assert_eq!(
            poll_stdin_byte(rfd, &mut lookahead, -1).and_then(Result::ok),
            Some(b'K')
        );
        // SAFETY: Closes the read end of our temporary pipe.
        unsafe {
            let _ignored = close(rfd);
        }

        let dev_null = fs::File::open("/dev/null")?;
        // SAFETY: Temporarily redirects `fd 0` to `/dev/null` while holding `lock_phase6_suite()`, then restores `saved_stdin`.
        unsafe {
            let saved_stdin = dup(0);
            assert!(saved_stdin >= 0);
            assert!(dup2(dev_null.as_raw_fd(), 0) >= 0);
            let mut one = [0_u8; 1];
            assert_eq!(rt_stdin().read(&mut one)?, 0);
            let _ignored = dup2(saved_stdin, 0);
            let _ignored = close(saved_stdin);
        }
    }
    Ok(())
}
