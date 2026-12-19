//! Targeted branch-closure integration suite achieving 100.00% function, line, and branch
//! coverage across `coblang-rt-abi` (`cob_builtins_abi`, `cob_gcobol_posix_abi`, `field_abi`,
//! `cob_lifecycle_abi`, `m12_abi`, `m13_abi`, `xml_json_oo_abi`, `screen_abi`, and `fileio_abi`).

#![deny(clippy::indexing_slicing)]

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::Duration;

use coblang_common::{
    DigitCount, FileLockBatchHint, FileStatusKind, RecordLockSlotOffset, Result, ScaleFactor,
};
use coblang_decimal::{FixedDecimal, OverpunchDialect, PackedSignPolicy};
use coblang_fileio::storage::{OsRecordLockPort, RecordLockAttempt, RecordLockKind};
use coblang_hir::{
    BlankZeroSpec, HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileRetrySpec, HirFileSharingMode, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat, HirType, JustifiedSpec, NumericSignSpec,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pic::MoveFieldDesc;
use coblang_rt::{
    CAbiThreadState, COB_TYPE_ALPHANUMERIC, CobField, CobFieldAttr, CobModule,
    cob_builtins_abi::{
        CBL_GC_NANOSLEEP, cobol_sleep_second_duration, nanosleep_with_meta, sleep_with_meta,
        thunk_builtin_cob_getenv,
    },
    cob_cancel_field,
    cob_gcobol_posix_abi::parse_posix_tz_spec,
    cob_tidy, coblang_rt_dec_begin, coblang_rt_dec_push_ascii, coblang_rt_dec_store,
    coblang_rt_get_call_param, coblang_rt_m12_begin, coblang_rt_m12_eval_bytes,
    coblang_rt_m12_eval_to_dec, coblang_rt_m12_pop_dec_arg, coblang_rt_m12_push_bytes_arg,
    coblang_rt_m12_push_keyword_arg, coblang_rt_m13_set_turn, coblang_rt_register_callfh,
    coblang_rt_register_static_entry, coblang_rt_screen_begin_stmt,
    coblang_rt_screen_execute_accept, coblang_rt_screen_execute_display,
    coblang_rt_screen_stage_display_item, coblang_rt_screen_stage_edit_item,
    coblang_rt_vfs_mount_file, coblang_rt_vfs_reset,
    fileio_abi::{
        CBL_OC_COMMIT, CBL_OC_ROLLBACK, EXTFH, OsByteRangeLockAdapter, close_all_open_connectors,
        test_support as fio,
    },
    m12_abi::reset_m12_state,
    m13_abi::reset_m13_state,
    restore_static_tu_entries,
    screen_abi::{push_test_stdin_bytes, reset_screen_runtime_state, set_test_stdio_fds},
    set_force_memory_vfs_mode, with_c_abi_state, with_c_abi_thread_state,
    xml_json_oo_abi::{
        coblang_rt_m20_xml_parse_end,
        test_support::{
            reset_m20_state, xml_parse_begin_slice, xml_parse_feed_slice, xml_parse_validated_slice,
        },
    },
};
use coblang_rt_core::{
    desc_codec::{RuntimeFieldSpec, encode_field_spec},
    exceptions::ExceptionCode,
    fileio_wire::{
        FileConnectorWireSpec, WireAltKey, WireAssignKind, WireConnectorIdentity,
        append_wire_lock_batch_hint, encode_file_connector_spec,
    },
    with_global_runtime,
};

/// Process-wide mutex serializing global runtime and environment mutations in this binary.
static SUITE_LOCK: Mutex<()> = Mutex::new(());

/// Monotonic nonce for isolated per-test temporary directories.
static SUITE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Acquires [`SUITE_LOCK`] and resets runtime subsystems to a clean baseline.
fn lock_clean_suite() -> MutexGuard<'static, ()> {
    let guard = SUITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cob_tidy();
    close_all_open_connectors();
    coblang_rt_register_callfh(None);
    set_force_memory_vfs_mode(false);
    coblang_rt_vfs_reset();
    reset_m12_state();
    reset_m13_state();
    reset_m20_state();
    reset_screen_runtime_state();
    guard
}

/// Sets process environment variable `key` to `val` under [`SUITE_LOCK`].
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Environment variable value.
fn set_suite_env(key: &str, val: &str) {
    #[expect(
        unsafe_code,
        reason = "Serialized by `SUITE_LOCK` within this single-binary integration suite."
    )]
    // SAFETY: Caller holds `SUITE_LOCK`, preventing concurrent environment access in this process.
    unsafe {
        std::env::set_var(key, val);
    }
}

/// Removes process environment variable `key` under [`SUITE_LOCK`].
///
/// # Arguments
///
/// * `key` - Environment variable name.
fn unset_suite_env(key: &str) {
    #[expect(
        unsafe_code,
        reason = "Serialized by `SUITE_LOCK` within this single-binary integration suite."
    )]
    // SAFETY: Caller holds `SUITE_LOCK`, preventing concurrent environment access in this process.
    unsafe {
        std::env::remove_var(key);
    }
}

/// Creates a fresh temporary directory for file-I/O and schema tests.
///
/// # Errors
///
/// Returns an error if directory creation fails.
fn make_suite_dir() -> Result<PathBuf> {
    let id = SUITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-slice4-{}-{id}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Builds a `PIC X(len)` [`RuntimeFieldSpec`] byte vector.
///
/// # Arguments
///
/// * `len` - Byte width of the alphanumeric field.
fn alpha_spec(len: u32) -> Vec<u8> {
    encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: len,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    })
}

/// Builds a `PIC S9(4)` zoned-decimal [`RuntimeFieldSpec`] byte vector.
///
/// # Errors
///
/// Returns an error if digit or scale bounds construction fails.
fn zoned4_spec() -> Result<Vec<u8>> {
    Ok(encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty: HirType::ZonedDecimal {
                digits: DigitCount::try_new(4)?,
                scale: ScaleFactor::try_new(0)?,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            overpunch: OverpunchDialect::AsciiGnu,
            decimal_char: b'.',
            currency_symbol: '$',
            display_style: coblang_hir::HirDisplayStyle::GnuPrettyWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    }))
}

/// Dummy static TU entry callback returning `0`.
const extern "C" fn dummy_static_entry() -> i32 {
    0
}

/// Builds a serialized [`FileConnectorWireSpec`] for `org_acc` and `lock_share`.
///
/// # Arguments
///
/// * `unit_fc` - `(owner_unit, owner_fc)` identity pair.
/// * `file_name` - Logical COBOL file connector name.
/// * `path` - Literal physical/VFS file path.
/// * `org_acc` - `(HirFileOrganization, HirFileAccessMode)` pair.
/// * `lock_share` - `(HirFileLockMode, Option<HirFileSharingMode>, FileLockBatchHint)` tuple.
fn build_file_wire(
    unit_fc: (u32, u32),
    file_name: &str,
    path: &Path,
    org_acc: (HirFileOrganization, HirFileAccessMode),
    lock_share: (
        HirFileLockMode,
        Option<HirFileSharingMode>,
        FileLockBatchHint,
    ),
) -> Vec<u8> {
    let pk_segs = if org_acc.0 == HirFileOrganization::Indexed {
        vec![HirKeySegment {
            offset: 0,
            length: 4,
        }]
    } else {
        Vec::new()
    };
    let alt_keys = if org_acc.0 == HirFileOrganization::Indexed {
        vec![WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 4,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenAllByte(b' ')),
        }]
    } else {
        Vec::new()
    };
    let spec = FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: unit_fc.0,
            owner_fc: unit_fc.1,
        },
        file_name: String::from(file_name),
        organization: org_acc.0,
        access_mode: org_acc.1,
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        padding_byte: b' ',
        optionality: HirFileOptionality::Optional,
        assign: WireAssignKind::Literal(path.to_string_lossy().into_owned()),
        lock_mode: lock_share.0,
        sharing_mode: lock_share.1,
        relative_key_digits: if org_acc.0 == HirFileOrganization::Relative {
            4
        } else {
            0
        },
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: pk_segs,
        alternate_keys: alt_keys,
    };
    let mut bytes = encode_file_connector_spec(&spec);
    append_wire_lock_batch_hint(&mut bytes, lock_share.2);
    bytes
}

/// Opens `spec` in `mode` (`0=Input, 1=Output, 2=Io, 3=Extend`) and asserts success.
///
/// # Arguments
///
/// * `spec` - Serialized connector wire spec.
/// * `mode` - Open mode code.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn open_ok(spec: &[u8], mode: i32) {
    let mut st = [0_u8; 2];
    assert_eq!(
        fio::file_open(Some(spec), None, (mode, 0), (-1, 0, 0, 0), Some(&mut st), 0),
        0
    );
}

/// Attempts `OPEN` on `spec` in `mode` without asserting status.
///
/// # Arguments
///
/// * `spec` - Serialized connector wire spec.
/// * `mode` - Open mode code.
fn try_open(spec: &[u8], mode: i32) {
    let mut st = [0_u8; 2];
    let _ignored = fio::file_open(Some(spec), None, (mode, 0), (-1, 0, 0, 0), Some(&mut st), 0);
}

/// Writes `rec` to `spec` with `rel_key` and asserts success.
///
/// # Arguments
///
/// * `spec` - Serialized connector wire spec.
/// * `rec` - 8-byte record payload.
/// * `rel_key` - 1-based `RELATIVE KEY` (`-1` when unused).
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn write_ok(spec: &[u8], rec: &[u8], rel_key: i64) {
    let mut st = [0_u8; 2];
    assert_eq!(
        fio::file_write(
            Some(spec),
            Some(rec),
            (0, 0),
            (rel_key, 0, 0),
            Some(&mut st),
            0
        ),
        0
    );
}

/// Closes `spec` normally and asserts success.
///
/// # Arguments
///
/// * `spec` - Serialized connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn close_ok(spec: &[u8]) {
    let mut st = [0_u8; 2];
    assert_eq!(fio::file_close(Some(spec), 0, Some(&mut st), 0), 0);
}

/// Executes `READ` on `spec` with `(read_kind, rel_key_in)` and `lock_code`, returning the ABI code.
///
/// # Arguments
///
/// * `spec` - Serialized connector wire spec.
/// * `rec` - Destination record buffer.
/// * `kind_rel` - `(read_kind, rel_key_in)` pair.
/// * `key` - Optional explicit `KEY IS` slice.
/// * `lock_code` - Lock policy + encoded retry bits.
/// * `st` - Output 2-byte `FILE STATUS` buffer.
fn read_with(
    spec: &[u8],
    rec: &mut [u8],
    kind_rel: (i32, i64),
    key: Option<&[u8]>,
    lock_code: i32,
    st: &mut [u8; 2],
) -> i32 {
    fio::file_read(
        Some(spec),
        Some(rec),
        0,
        (kind_rel.0, 0, kind_rel.1),
        key,
        (lock_code, 0, 0),
        Some(st),
    )
}

/// Pushes a decimal string onto the global decimal stack and pops it into the active M12 frame.
///
/// # Arguments
///
/// * `lit` - Decimal literal text.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn stage_m12_dec(lit: &str) {
    let val = FixedDecimal::parse_str(lit).unwrap_or(FixedDecimal::ZERO);
    with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(val));
    assert_eq!(coblang_rt_m12_pop_dec_arg(), 0);
}

/// Covers `COBLANG_SLEEP_SCALE_MS`, `CBL_GC_NANOSLEEP`, and `thunk_builtin_cob_getenv` null-word guard.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises FFI sleep helpers and `CBL_GC_NANOSLEEP`."
)]
fn builtins_sleep_scale_gc_nanosleep_and_getenv_thunk() {
    let _g = lock_clean_suite();
    unset_suite_env("COBLANG_FAST_SLEEP");
    unset_suite_env("COBLANG_SLEEP_SCALE_MS");

    set_suite_env("COBLANG_SLEEP_SCALE_MS", "bad");
    assert_eq!(cobol_sleep_second_duration(), Duration::from_secs(1));
    set_suite_env("COBLANG_SLEEP_SCALE_MS", "0");
    assert_eq!(cobol_sleep_second_duration(), Duration::from_secs(1));
    set_suite_env("COBLANG_SLEEP_SCALE_MS", "3");
    assert_eq!(cobol_sleep_second_duration(), Duration::from_millis(3));

    let nanos_ascii = b"1000000";
    for scale in ["bad", "0", "1500", "2"] {
        set_suite_env("COBLANG_SLEEP_SCALE_MS", scale);
        // SAFETY: `nanos_ascii` points to 7 readable ASCII bytes.
        let rc = unsafe { nanosleep_with_meta(nanos_ascii.as_ptr(), nanos_ascii.len(), false) };
        assert_eq!(rc, 0);
    }

    set_suite_env("COBLANG_FAST_SLEEP", "1");
    set_suite_env("COBLANG_SLEEP_SCALE_MS", "1");
    let secs_ascii = b"1";
    // SAFETY: `secs_ascii` points to 1 readable ASCII byte.
    let s_rc = unsafe { sleep_with_meta(secs_ascii.as_ptr(), secs_ascii.len(), false) };
    assert_eq!(s_rc, 0);

    // SAFETY: `ptr::null()` tests null guard; `b"00001000"` spans 8 readable bytes.
    unsafe {
        assert_eq!(CBL_GC_NANOSLEEP(ptr::null()), -1);
        assert_eq!(CBL_GC_NANOSLEEP(b"00001000".as_ptr()), 0);
    }

    // SAFETY: Null pointer exercises `thunk_builtin_cob_getenv` null-word guard.
    assert_eq!(unsafe { thunk_builtin_cob_getenv(1, ptr::null()) }, 0);
    unset_suite_env("COBLANG_FAST_SLEEP");
    unset_suite_env("COBLANG_SLEEP_SCALE_MS");
}

/// Covers `parse_posix_tz_spec` digit delimiter and `coblang_rt_dec_store` with `EC-SIZE-OVERFLOW` enabled.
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
    reason = "Exercises `coblang_rt_dec_push_ascii` and `coblang_rt_dec_store`."
)]
fn posix_tz_digit_delimiter_and_field_dec_store_ec_size() -> Result<()> {
    let _g = lock_clean_suite();
    let (std_n, dst_n, off, dst_flag) = parse_posix_tz_spec("EST5EDT4");
    assert_eq!(
        (std_n.as_str(), dst_n.as_str(), off, dst_flag),
        ("EST", "EDT", 18_000, 1)
    );

    let ec_id = i32::from(ExceptionCode::EcSizeOverflow.to_abi_id());
    assert_eq!(coblang_rt_m13_set_turn(ec_id, 1), 0);
    let spec = zoned4_spec()?;
    let mut dst = *b"0000";
    coblang_rt_dec_begin();
    // SAFETY: `b"42"` and `dst`/`spec` buffers match their exact byte lengths.
    unsafe {
        assert_eq!(coblang_rt_dec_push_ascii(b"42".as_ptr(), 2), 0);
        let rc = coblang_rt_dec_store(
            dst.as_mut_ptr(),
            dst.len(),
            spec.as_ptr(),
            spec.len(),
            0,
            0,
            0,
        );
        assert_eq!(rc, 0);
    }
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    Ok(())
}

/// Probes [`CAbiThreadState`] via a single function pointer so one monomorphization of
/// [`with_c_abi_thread_state`] executes both equal-epoch and stale-epoch branches.
///
/// # Arguments
///
/// * `tls` - Active per-thread C-ABI state.
fn probe_and_tag_tls_epoch(tls: &mut CAbiThreadState) -> (u64, bool) {
    let was_empty = tls.last_unresolved_call.is_empty();
    tls.last_unresolved_call = String::from("STALE");
    (tls.epoch, was_empty)
}

/// Covers `CAbiThreadState::drop` with zero `fallback_module_addr`, `with_c_abi_thread_state`, and epoch resets.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Reclaims `Box<CobModule>` prior to testing `fallback_module_addr == 0` drop arm."
)]
fn lifecycle_thread_epoch_reset_and_drop_zero_fallback() {
    let _g = lock_clean_suite();
    let mut zero_fallback = CAbiThreadState::default();
    if zero_fallback.fallback_module_addr != 0 {
        // SAFETY: `CAbiThreadState::default` allocated `fallback_module_addr` via `Box::into_raw`.
        unsafe {
            drop(Box::from_raw(
                zero_fallback.fallback_module_addr as *mut CobModule,
            ));
        }
        zero_fallback.fallback_module_addr = 0;
    }
    drop(zero_fallback);

    let (tx_step, rx_step) = mpsc::channel::<u8>();
    let (tx_ack, rx_ack) = mpsc::channel::<u64>();
    assert!(coblang_rt::cob_lifecycle_abi::current_c_abi_thread_epoch() >= 1);
    let handle = thread::spawn(move || {
        let (ep0, empty0) = with_c_abi_thread_state(probe_and_tag_tls_epoch);
        assert!(empty0);
        let _ignored = tx_ack.send(ep0);
        if rx_step.recv().is_ok() {
            let (ep1, empty1) = with_c_abi_thread_state(probe_and_tag_tls_epoch);
            assert!(empty1);
            let _ignored = tx_ack.send(ep1);
        }
        if rx_step.recv().is_ok() {
            with_c_abi_state(|st| {
                assert_eq!(st.last_unresolved_call, "");
            });
            let _ignored = tx_ack.send(1);
        }
    });

    let ep0 = rx_ack.recv().unwrap_or(0);
    cob_tidy();
    let _ignored = tx_step.send(1);
    let ep1 = rx_ack.recv().unwrap_or(0);
    assert!(ep1 > ep0);
    cob_tidy();
    let _ignored = tx_step.send(2);
    let _ignored = rx_ack.recv();
    let _ignored = handle.join();
}

/// Covers `extract_field_module_cstr`, selectors `-2`/`-10`/`-11`, `m13_abi::stage_turn_file_scope`, and static TU flags.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `cob_cancel_field`, `coblang_rt_get_call_param`, and `coblang_rt_register_static_entry`."
)]
fn lifecycle_field_extract_special_ops_m13_turn_and_static_tu() {
    let _g = lock_clean_suite();
    let attr = CobFieldAttr {
        field_type: COB_TYPE_ALPHANUMERIC,
        digits: 0,
        scale: 0,
        flags: 0,
        pic_ptr: ptr::null(),
    };
    let mut blanks = *b"    ";
    let null_data_fld = CobField {
        size: 4,
        data: ptr::null_mut(),
        attr: &raw const attr,
    };
    let zero_len_fld = CobField {
        size: 0,
        data: blanks.as_mut_ptr(),
        attr: &raw const attr,
    };
    let blank_fld = CobField {
        size: blanks.len(),
        data: blanks.as_mut_ptr(),
        attr: &raw const attr,
    };
    // SAFETY: All three `CobField` structs uphold pointer/size invariants.
    unsafe {
        cob_cancel_field(&raw const null_data_fld);
        cob_cancel_field(&raw const zero_len_fld);
        cob_cancel_field(&raw const blank_fld);
    }

    let sp = alpha_spec(3);
    let val3 = *b"XYZ";
    let mut empty_ret_pkt = [
        val3.as_ptr() as usize as u64,
        0,
        sp.as_ptr() as usize as u64,
        sp.len() as u64,
    ];
    let mut full_ret_pkt = [
        val3.as_ptr() as usize as u64,
        3,
        sp.as_ptr() as usize as u64,
        sp.len() as u64,
    ];
    let mut out_len = 99_u64;
    let mut aligned_cstr_words = [0_u64; 4];
    let turn_bytes = b"F_TURN_A\t \tF_TURN_B\0";
    // SAFETY: `aligned_cstr_words` holds 32 writable bytes (`>= turn_bytes.len()`).
    unsafe {
        ptr::copy_nonoverlapping(
            turn_bytes.as_ptr(),
            aligned_cstr_words.as_mut_ptr().cast::<u8>(),
            turn_bytes.len(),
        );
    }
    let sel_m2 = (-2_i64).cast_unsigned();
    let sel_m10 = (-10_i64).cast_unsigned();
    let sel_m11 = (-11_i64).cast_unsigned();
    // SAFETY: Packets and aligned C-string buffers match negative-selector contracts of `coblang_rt_get_call_param`.
    unsafe {
        let _ignored = coblang_rt_get_call_param(sel_m2, empty_ret_pkt.as_mut_ptr());
        with_c_abi_state(|st| st.last_cobol_return = None);
        let _ignored = coblang_rt_get_call_param(sel_m10, ptr::null_mut());
        let _ignored = coblang_rt_get_call_param(sel_m10, &raw mut out_len);
        assert_eq!(out_len, 99);

        let _ignored = coblang_rt_get_call_param(sel_m2, full_ret_pkt.as_mut_ptr());
        let _ignored = coblang_rt_get_call_param(sel_m10, &raw mut out_len);
        assert_eq!(out_len, 3);

        let _ignored = coblang_rt_get_call_param(sel_m11, aligned_cstr_words.as_mut_ptr());
        assert_eq!(coblang_rt_m13_set_turn(0, 1), 0);
        let _ignored = coblang_rt_get_call_param(sel_m11, ptr::null_mut());

        for name in [
            b"SLICE4_COMP_C\t4".as_slice(),
            b"SLICE4_COMP_C\t8".as_slice(),
            b"SLICE4_FRESH_8\t8".as_slice(),
        ] {
            coblang_rt_register_static_entry(
                name.as_ptr(),
                name.len(),
                Some(dummy_static_entry),
                None,
                None,
            );
        }
    }
    restore_static_tu_entries();
}

/// Covers `m12_abi` `FindString` (`AFTER`, `__EBCDIC_EXEC__`, `LAST`), `DisplayOf` CCSID, and `NationalOf` branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises M12 C-ABI staging and evaluation entrypoints."
)]
fn m12_find_string_display_of_and_national_of_branches() {
    let _g = lock_clean_suite();
    let find_id = i32::from(IntrinsicId::FindString.to_abi_code());

    assert_eq!(coblang_rt_m12_begin(find_id, 0), 0);
    // SAFETY: Valid slice pointers and lengths.
    unsafe {
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"ABCABC".as_ptr(), 6, 0), 0);
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"BC".as_ptr(), 2, 0), 0);
    }
    assert_eq!(coblang_rt_m12_eval_to_dec(), 0);

    assert_eq!(coblang_rt_m12_begin(find_id, 0), 0);
    let ebc_hay = [0x81_u8, 0x82, 0xC1, 0xC2];
    let ebc_needle = [0x81_u8, 0x82];
    // SAFETY: Valid slice pointers and lengths.
    unsafe {
        assert_eq!(coblang_rt_m12_push_bytes_arg(ebc_hay.as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_m12_push_bytes_arg(ebc_needle.as_ptr(), 2, 0), 0);
        assert_eq!(coblang_rt_m12_push_keyword_arg(b"ANYCASE".as_ptr(), 7), 0);
        assert_eq!(
            coblang_rt_m12_push_keyword_arg(b"__EBCDIC_EXEC__".as_ptr(), 15),
            0
        );
        assert_eq!(coblang_rt_m12_push_keyword_arg(b"AFTER".as_ptr(), 5), 0);
    }
    stage_m12_dec("1");
    assert_eq!(coblang_rt_m12_eval_to_dec(), 0);

    assert_eq!(coblang_rt_m12_begin(find_id, 0), 0);
    // SAFETY: Valid slice pointers and lengths.
    unsafe {
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"ABCABC".as_ptr(), 6, 0), 0);
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"BC".as_ptr(), 2, 0), 0);
        assert_eq!(coblang_rt_m12_push_keyword_arg(b"LAST".as_ptr(), 4), 0);
        assert_eq!(coblang_rt_m12_push_keyword_arg(b"AFTER".as_ptr(), 5), 0);
    }
    stage_m12_dec("1");
    assert_eq!(coblang_rt_m12_eval_to_dec(), 0);

    let mut out_ptr: *const u8 = ptr::null();
    let mut out_len = 0_i64;
    let utf16_a = [0x00_u8, b'A'];
    assert_eq!(
        coblang_rt_m12_begin(i32::from(IntrinsicId::DisplayOf.to_abi_code()), 0),
        0
    );
    // SAFETY: Valid UTF-16BE slice and output slots.
    unsafe {
        assert_eq!(coblang_rt_m12_push_bytes_arg(utf16_a.as_ptr(), 2, 1), 0);
        stage_m12_dec("1208");
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len),
            0
        );
    }
    assert_eq!(out_len, 1);

    for mode in 0..3_u8 {
        assert_eq!(
            coblang_rt_m12_begin(i32::from(IntrinsicId::NationalOf.to_abi_code()), 0),
            0
        );
        // SAFETY: Valid slices and output slots.
        unsafe {
            assert_eq!(coblang_rt_m12_push_bytes_arg(b"Hi".as_ptr(), 2, 0), 0);
            match mode {
                0 => stage_m12_dec("819"),
                1 => assert_eq!(coblang_rt_m12_push_bytes_arg(b"?".as_ptr(), 1, 1), 0),
                _ => assert_eq!(coblang_rt_m12_push_bytes_arg(b"UTF-8".as_ptr(), 5, 0), 0),
            }
            assert_eq!(
                coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len),
                0
            );
        }
        assert_eq!(out_len, 4);
    }
}

/// Covers `coblang_rt_xml_parse_validated`, `load_external_xml_schema` (VFS, `DD_`, disk), and CCSID feeds.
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
    reason = "Calls `coblang_rt_vfs_mount_file` with valid byte slices."
)]
fn xml_parse_validated_schemas_vfs_ddname_and_encodings() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let xsd_bytes = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"><xs:element name="r" type="xs:string"/></xs:schema>"#;
    let xsd_path = dir.join("ok.xsd");
    fs::write(&xsd_path, xsd_bytes)?;

    xml_parse_validated_slice(-999, 0, 0, b"");

    let s0 = xml_parse_begin_slice(b"t.cob", 1, 0);
    xml_parse_validated_slice(s0, -1, 0, b"");
    xml_parse_validated_slice(s0, 0, 1, xsd_bytes);
    xml_parse_validated_slice(s0, 1208, 2, b"   ");
    xml_parse_feed_slice(s0, b"<r>ok</r>");
    coblang_rt_m20_xml_parse_end(s0);

    set_force_memory_vfs_mode(true);
    let sv = xml_parse_begin_slice(b"t.cob", 2, 0);
    xml_parse_validated_slice(sv, 0, 2, b"/missing_slice4.xsd");
    let vfs_name = b"/mounted_slice4.xsd";
    // SAFETY: `vfs_name` and `xsd_bytes` are valid slices.
    let mrc = unsafe {
        coblang_rt_vfs_mount_file(
            vfs_name.as_ptr(),
            vfs_name.len() as u64,
            xsd_bytes.as_ptr(),
            xsd_bytes.len() as u64,
        )
    };
    assert_eq!(mrc, 0);
    xml_parse_validated_slice(sv, 0, 2, vfs_name);
    coblang_rt_m20_xml_parse_end(sv);
    set_force_memory_vfs_mode(false);

    let sd = xml_parse_begin_slice(b"t.cob", 3, 0);
    xml_parse_validated_slice(sd, 0, 2, b"/nonexistent_slice4_schema_xyz.xsd");
    let xsd_str = xsd_path.to_string_lossy().into_owned();
    xml_parse_validated_slice(sd, 0, 2, xsd_str.as_bytes());
    unset_suite_env("SLICE4XSD");
    set_suite_env("DD_SLICE4XSD", &xsd_str);
    xml_parse_validated_slice(sd, 0, 2, b"SLICE4XSD");
    unset_suite_env("DD_SLICE4XSD");
    set_suite_env("SLICE4XSD", &xsd_str);
    xml_parse_validated_slice(sd, 0, 2, b"SLICE4XSD");
    unset_suite_env("SLICE4XSD");
    coblang_rt_m20_xml_parse_end(sd);

    for (ccsid, chunk) in [
        (999_999, b"<r/>".as_slice()),
        (819, b"<r/>".as_slice()),
        (367, &[0xFF_u8]),
    ] {
        let se = xml_parse_begin_slice(b"t.cob", 4, 0);
        xml_parse_validated_slice(se, ccsid, 0, b"");
        xml_parse_feed_slice(se, chunk);
        coblang_rt_m20_xml_parse_end(se);
    }

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `COMBINED_COLOR_TAG` `fg`/`bg` display, SGR-1006 live mouse packets, and `> 4`-byte `CRT STATUS`.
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
    reason = "Exercises M19 C-ABI screen display and accept functions."
)]
fn screen_sgr1006_mouse_combined_colors_and_wide_crt_status() -> Result<()> {
    let _g = lock_clean_suite();
    #[cfg(unix)]
    let eof_reader = {
        use std::os::fd::AsRawFd as _;
        let (r, w) = std::io::pipe()?;
        drop(w);
        set_test_stdio_fds(r.as_raw_fd(), -1);
        r
    };
    #[cfg(not(unix))]
    set_test_stdio_fds(-1, -1);

    let mut cob_crt = *b"0000";
    let combined = 0x4000_0000_i32 | 0x0103;
    coblang_rt_screen_begin_stmt();
    // SAFETY: `b"HI"` spans 2 bytes and `cob_crt` spans 4 writable bytes.
    unsafe {
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            4,
            1,
            1,
            1,
            1,
            0,
            combined,
            combined,
            0,
            2,
            0,
            b"HI".as_ptr(),
            2,
        );
        let rc = coblang_rt_screen_execute_display(
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            0,
            cob_crt.as_mut_ptr(),
        );
        assert_eq!(rc, 0);
    }

    unset_suite_env("COB_MOUSE_FLAGS");
    push_test_stdin_bytes(b"\x1b[<0;10;5M".iter().copied());
    let mut crt6_digits = *b"000000";
    coblang_rt_screen_begin_stmt();
    // SAFETY: `crt6_digits` spans 6 writable bytes and `cob_crt` spans 4 writable bytes.
    unsafe {
        let _ignored = coblang_rt_screen_execute_accept(
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            crt6_digits.as_mut_ptr(),
            6,
            cob_crt.as_mut_ptr(),
        );
    }
    assert_eq!(&crt6_digits, b"002005");

    set_suite_env("COB_MOUSE_FLAGS", "2047");
    let mut crt6_spaces = *b"      ";
    for pkt in [
        b"\x1b[<0;10;5m".as_slice(),
        b"\x1b[<0;10".as_slice(),
        b"\x1b[<0000000000000000000000000000000000".as_slice(),
        b"\x1b[M".as_slice(),
    ] {
        reset_screen_runtime_state();
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd as _;
            set_test_stdio_fds(eof_reader.as_raw_fd(), -1);
        }
        push_test_stdin_bytes(pkt.iter().copied());
        coblang_rt_screen_begin_stmt();
        // SAFETY: Valid register buffers.
        unsafe {
            let _ignored = coblang_rt_screen_execute_accept(
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                crt6_spaces.as_mut_ptr(),
                6,
                cob_crt.as_mut_ptr(),
            );
        }
    }
    unset_suite_env("COB_MOUSE_FLAGS");
    #[cfg(unix)]
    drop(eof_reader);
    reset_screen_runtime_state();
    Ok(())
}

/// Covers X10 live mouse click terminating an editable `ACCEPT` field (`mouse_pos` cursor clamping).
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_screen_stage_edit_item` and `coblang_rt_screen_execute_accept`."
)]
fn screen_x10_mouse_terminating_editable_field() {
    let _g = lock_clean_suite();
    set_suite_env("COB_MOUSE_FLAGS", "2047");
    set_test_stdio_fds(-1, -1);
    push_test_stdin_bytes([0x1B, b'[', b'M', 32, 40, 35]);

    let mut cob_crt = *b"0000";
    let sp4 = alpha_spec(4);
    let mut edit_buf = *b"ABCD";
    coblang_rt_screen_begin_stmt();
    // SAFETY: `edit_buf` (4 bytes) and `sp4` remain valid through `execute_accept`.
    unsafe {
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            4,
            1,
            2,
            1,
            2,
            0,
            0,
            -1,
            -1,
            -1,
            4,
            1,
            edit_buf.as_ptr(),
            4,
            edit_buf.as_mut_ptr(),
            4,
            sp4.as_ptr(),
            sp4.len(),
        );
        let _ignored = coblang_rt_screen_execute_accept(
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            0,
            cob_crt.as_mut_ptr(),
        );
    }
    unset_suite_env("COB_MOUSE_FLAGS");
    reset_screen_runtime_state();
}

/// Covers `OsByteRangeLockAdapter` shared locks, cached sidecars, missing `lock_dir`, and pipe `F_SETLK` errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_os_byte_lock_adapter_branches_and_pipe_faults() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let existing = dir.join("data.isam");
    fs::write(&existing, b"isam")?;
    let missing = dir.join("uncreated.isam");
    let slot = RecordLockSlotOffset::from_key_bytes(b"KEY-0001");

    let adapter = OsByteRangeLockAdapter::new(dir.clone());
    assert_eq!(
        adapter.try_acquire_record_lock(&existing, slot, RecordLockKind::Shared)?,
        RecordLockAttempt::Granted
    );
    assert_eq!(
        adapter.try_acquire_record_lock(&existing, slot, RecordLockKind::Shared)?,
        RecordLockAttempt::Granted
    );
    adapter.release_record_lock(&existing, slot)?;
    assert_eq!(
        adapter.try_acquire_record_lock(&missing, slot, RecordLockKind::Shared)?,
        RecordLockAttempt::Granted
    );
    adapter.release_record_lock(&missing, slot)?;
    adapter.release_record_lock(&missing, slot)?;

    let bad_dir_adapter = OsByteRangeLockAdapter::new(dir.join("no-such-subdir").join("nested"));
    assert!(
        bad_dir_adapter
            .try_acquire_record_lock(&existing, slot, RecordLockKind::Exclusive)
            .is_err()
    );
    assert!(
        bad_dir_adapter
            .release_record_lock(&existing, slot)
            .is_err()
    );

    let pipe_target = dir.join("pipe_fault.isam");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let opath_file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(0o1000_0000)
            .open(&existing)?;
        fio::inject_pipe_sidecar_for_lock_error_test(&adapter, &pipe_target, opath_file);
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        use std::os::fd::OwnedFd;
        let (reader, _writer) = std::io::pipe()?;
        fio::inject_pipe_sidecar_for_lock_error_test(
            &adapter,
            &pipe_target,
            fs::File::from(OwnedFd::from(reader)),
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::OwnedHandle;
        let (reader, _writer) = std::io::pipe()?;
        fio::inject_pipe_sidecar_for_lock_error_test(
            &adapter,
            &pipe_target,
            fs::File::from(OwnedHandle::from(reader)),
        );
    }
    assert!(
        adapter
            .try_acquire_record_lock(&pipe_target, slot, RecordLockKind::Exclusive)
            .is_err()
    );
    assert!(adapter.release_record_lock(&pipe_target, slot).is_err());

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `MemoryVfs` ISAM/Relative WAL checkpoints, `COMMIT`, `capture_pre_truncate_checkpoint`, and exit cleanup.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_vfs_wal_commit_reopen_and_relative_checkpoints() {
    let _g = lock_clean_suite();
    set_force_memory_vfs_mode(true);

    let vfs_isam = PathBuf::from("/slice4_vfs.isam");
    let isam_w = build_file_wire(
        (701, 1),
        "VFSI",
        &vfs_isam,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_w, 1);
    write_ok(&isam_w, b"K001AAAA", -1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    write_ok(&isam_w, b"K002BBBB", -1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_ok(&isam_w);
    close_all_open_connectors();

    open_ok(&isam_w, 2);
    write_ok(&isam_w, b"K003TEMP", -1);
    close_ok(&isam_w);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_ok(&isam_w);
    open_ok(&isam_w, 1);
    close_all_open_connectors();

    let vfs_rel = PathBuf::from("/slice4_vfs.rel");
    let rel_w = build_file_wire(
        (701, 2),
        "VFSR",
        &vfs_rel,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&rel_w, 1);
    write_ok(&rel_w, b"SLOT0001", 1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_ok(&rel_w);
    close_all_open_connectors();
    open_ok(&rel_w, 2);
    close_all_open_connectors();
    set_force_memory_vfs_mode(false);
}

/// Covers disk ISAM orphan `.wal` / `.wal.own` recovery and corrupt/missing `replay_closed_isam_wal`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_disk_isam_orphan_wal_recovery_branches() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    assert!(!fio::replay_closed_isam_wal_for_test(
        &dir.join("missing.isam")
    ));

    let bad_isam = dir.join("corrupt.isam");
    let bad_wal = dir.join("corrupt.isam.wal");
    let bad_own = dir.join("corrupt.isam.wal.own");
    fs::write(&bad_isam, b"not-isam")?;
    fs::write(&bad_wal, b"stub-wal")?;
    let bad_w = build_file_wire(
        (702, 1),
        "BADI",
        &bad_isam,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    try_open(&bad_w, 0);
    close_all_open_connectors();

    fs::write(&bad_wal, b"stub-wal")?;
    fs::write(&bad_own, b"")?;
    let held_own = fio::acquire_flock_for_test(&bad_own, false);
    try_open(&bad_w, 0);
    if let Some(f) = held_own {
        fio::release_flock_for_test(f);
    }
    close_all_open_connectors();
    try_open(&bad_w, 0);
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers closed-dirty ISAM WAL `ROLLBACK` (`I-O` and `EXTEND`), co-open sequential connectors, and contended `.wal.own`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_disk_isam_closed_dirty_rollback_io_and_extend() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let isam_p = dir.join("tx.isam");
    let isam_w = build_file_wire(
        (702, 2),
        "TXIS",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_w, 1);
    write_ok(&isam_w, b"K001BASE", -1);
    close_ok(&isam_w);
    close_all_open_connectors();

    let other_p = dir.join("other.seq");
    fs::write(&other_p, b"OTHER123")?;
    let other_seq = build_file_wire(
        (702, 3),
        "OSEQ",
        &other_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    let same_seq = build_file_wire(
        (702, 4),
        "SSEQ",
        &isam_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_w, 2);
    open_ok(&other_seq, 0);
    open_ok(&same_seq, 0);
    write_ok(&isam_w, b"K002TEMP", -1);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_ok(&other_seq);
    close_ok(&same_seq);

    // Pipe connector `(702, 0)` (`c.pipe.is_some()`) and sibling Sequential `(702, 1)` named `"TXIS"`
    // exercise `c.pipe.is_none() == false` and non-`Indexed` `isam_reattach_after_rollback` during closed WAL rollback.
    let pipe_w = build_file_wire(
        (702, 0),
        "P702",
        Path::new("|cat >/dev/null"),
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    let shadow_seq_w = build_file_wire(
        (702, 1),
        "TXIS",
        &other_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&pipe_w, 1);
    open_ok(&shadow_seq_w, 0);
    close_ok(&shadow_seq_w);

    write_ok(&isam_w, b"K003TEMP", -1);
    close_ok(&isam_w);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_ok(&pipe_w);
    close_ok(&shadow_seq_w);

    let isam_ext_w = build_file_wire(
        (702, 5),
        "TXIE",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Sequential),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&isam_ext_w, 3);
    write_ok(&isam_ext_w, b"K009EXTD", -1);
    close_ok(&isam_ext_w);
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    let tx_own = dir.join("tx.isam.wal.own");
    let held_tx_own = fio::acquire_flock_for_test(&tx_own, false);
    close_all_open_connectors();
    if let Some(f) = held_tx_own {
        fio::release_flock_for_test(f);
    }

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `no_rollback` ISAM open/commit/rollback, batch hints (`MassUpdate`/`BulkAddition`), and `UNLOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_isam_no_rollback_batch_hints_and_unlock() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let isam_p = dir.join("b.isam");
    let mass_w = build_file_wire(
        (703, 1),
        "FNORB",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Default,
            None,
            FileLockBatchHint::MassUpdate,
        ),
    );
    open_ok(&mass_w, 1);
    write_ok(&mass_w, b"K001MASS", -1);
    close_all_open_connectors();

    set_suite_env("IO_FNORB", "no_rollback");
    open_ok(&mass_w, 2);
    assert_eq!(CBL_OC_COMMIT(), 0);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_all_open_connectors();
    unset_suite_env("IO_FNORB");

    let bulk_w = build_file_wire(
        (703, 2),
        "FBULK",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Default,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::BulkAddition,
        ),
    );
    open_ok(&bulk_w, 2);
    assert_eq!(fio::file_unlock(Some(&bulk_w), Some(&mut st), 0), 0);
    close_all_open_connectors();

    let share_w = build_file_wire(
        (703, 3),
        "FSHAR",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Default,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&share_w, 1);
    let _ignored = fs::remove_file(&isam_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers Relative direct `I-O` baseline, Sequential `TruncateToByteLen` commit paths, and `EXTFH` `UNLOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_relative_seq_truncate_checkpoints_and_extfh_unlock() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];

    let rel_p = dir.join("r.rel");
    let rel_w = build_file_wire(
        (703, 4),
        "FREL",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&rel_w, 1);
    write_ok(&rel_w, b"REL00001", 1);
    close_all_open_connectors();
    open_ok(&rel_w, 2);
    close_all_open_connectors();
    open_ok(&rel_w, 1);
    let _ignored = fs::remove_file(&rel_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    let seq_p = dir.join("s.seq");
    let seq_w = build_file_wire(
        (703, 5),
        "FSEQT",
        &seq_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    open_ok(&seq_w, 1);
    write_ok(&seq_w, b"SEQ00001", -1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    write_ok(&seq_w, b"SEQ00002", -1);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_ok(&seq_w);
    set_suite_env("IO_FSEQT", "no_rollback");
    open_ok(&seq_w, 2);
    unset_suite_env("IO_FSEQT");
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    open_ok(&seq_w, 3);
    let _ignored = fs::remove_file(&seq_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    close_all_open_connectors();

    coblang_rt_register_callfh(Some(EXTFH));
    open_ok(&seq_w, 1);
    assert_eq!(fio::file_unlock(Some(&seq_w), Some(&mut st), 0), 0);
    coblang_rt_register_callfh(None);
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `Sequential` and `Relative` `ADVANCING ON LOCK` reads and `REWRITE ... WITH NO LOCK` variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_seq_and_relative_advancing_lock_and_rewrite_no_lock() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let mut rec = [0_u8; 8];

    let seq_p = dir.join("adv.seq");
    let seq_w = build_file_wire(
        (704, 1),
        "ASEQ",
        &seq_p,
        (
            HirFileOrganization::Sequential,
            HirFileAccessMode::Sequential,
        ),
        (HirFileLockMode::Default, None, FileLockBatchHint::None),
    );
    let _ignored = fio::file_rewrite(Some(&seq_w), Some(b"FAIL0000"), -1, 0x4, Some(&mut st), 0);
    open_ok(&seq_w, 1);
    write_ok(&seq_w, b"SREC0001", -1);
    close_ok(&seq_w);
    open_ok(&seq_w, 2);
    assert_eq!(read_with(&seq_w, &mut rec, (0, -1), None, 5, &mut st), 0);
    assert_eq!(
        fio::file_rewrite(Some(&seq_w), Some(b"SREC0002"), -1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    let rel_p = dir.join("adv.rel");
    let rel_a = build_file_wire(
        (704, 2),
        "ARELA",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    let rel_b = build_file_wire(
        (704, 3),
        "ARELB",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&rel_a, 1);
    write_ok(&rel_a, b"RSLOT001", 1);
    write_ok(&rel_a, b"RSLOT002", 2);
    close_ok(&rel_a);

    open_ok(&rel_a, 2);
    open_ok(&rel_b, 2);
    assert_eq!(read_with(&rel_b, &mut rec, (2, 1), None, 0, &mut st), 0);
    let _ignored = read_with(&rel_a, &mut rec, (2, 2), None, 5, &mut st);
    close_ok(&rel_a);
    open_ok(&rel_a, 2);
    assert_eq!(read_with(&rel_a, &mut rec, (0, -1), None, 5, &mut st), 0);
    assert_eq!(&rec, b"RSLOT002");
    let _ignored = read_with(&rel_a, &mut rec, (0, -1), None, 5, &mut st);
    let _ignored = read_with(&rel_a, &mut rec, (1, -1), None, 5, &mut st);
    assert_eq!(
        fio::file_rewrite(Some(&rel_b), Some(b"RSLOT01B"), 1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    let rel_seq = build_file_wire(
        (704, 4),
        "ARELS",
        &rel_p,
        (HirFileOrganization::Relative, HirFileAccessMode::Sequential),
        (HirFileLockMode::Automatic, None, FileLockBatchHint::None),
    );
    open_ok(&rel_seq, 2);
    assert_eq!(read_with(&rel_seq, &mut rec, (0, -1), None, 0, &mut st), 0);
    assert_eq!(
        fio::file_rewrite(Some(&rel_seq), Some(b"RSLOT01C"), 0, 0x4, Some(&mut st), 0),
        0
    );
    assert_eq!(read_with(&rel_seq, &mut rec, (0, -1), None, 0, &mut st), 0);
    assert_eq!(
        fio::file_rewrite(Some(&rel_seq), Some(b"RSLOT02C"), -1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers Indexed `ADVANCING ON LOCK` (skip/EOF/`Previous`/corrupt page) and `REWRITE WITH NO LOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_indexed_advancing_on_lock_and_corrupt_leaf() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let mut rec = [0_u8; 8];

    let isam_p = dir.join("adv.isam");
    let ia = build_file_wire(
        (705, 1),
        "AISA",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    let ib = build_file_wire(
        (705, 2),
        "AISB",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&ia, 1);
    write_ok(&ia, b"K001AAAA", -1);
    write_ok(&ia, b"K002BBBB", -1);
    close_ok(&ia);

    open_ok(&ia, 2);
    open_ok(&ib, 2);
    assert_eq!(
        read_with(&ib, &mut rec, (2, -1), Some(b"K001"), 1, &mut st),
        0
    );
    assert_eq!(read_with(&ia, &mut rec, (0, -1), None, 5, &mut st), 0);
    assert_eq!(&rec, b"K002BBBB");
    let _ignored = read_with(&ia, &mut rec, (0, -1), None, 5, &mut st);
    let _ignored = read_with(&ia, &mut rec, (1, -1), None, 5, &mut st);
    assert_eq!(
        fio::file_rewrite(Some(&ib), Some(b"K001AAAB"), -1, 0x4, Some(&mut st), 0),
        0
    );
    close_all_open_connectors();

    open_ok(&ia, 0);
    OpenOptions::new()
        .write(true)
        .open(&isam_p)?
        .set_len(4096)?;
    let _ignored = read_with(&ia, &mut rec, (0, -1), None, 5, &mut st);
    assert_eq!(&st, b"30");
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Covers `run_with_lock_retry` (`Times`, `Seconds`, and `Forever`) for both timeout and mid-retry unlock.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_indexed_lock_retry_timeout_and_mid_retry_grant() -> Result<()> {
    let _g = lock_clean_suite();
    let dir = make_suite_dir()?;
    let mut st = [0_u8; 2];
    let mut rec = [0_u8; 8];

    let isam_p = dir.join("retry.isam");
    let ia = build_file_wire(
        (706, 1),
        "RISA",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    let ib = build_file_wire(
        (706, 2),
        "RISB",
        &isam_p,
        (HirFileOrganization::Indexed, HirFileAccessMode::Dynamic),
        (
            HirFileLockMode::Automatic,
            Some(HirFileSharingMode::AllOther),
            FileLockBatchHint::None,
        ),
    );
    open_ok(&ia, 1);
    write_ok(&ia, b"K001AAAA", -1);
    close_ok(&ia);

    open_ok(&ia, 2);
    open_ok(&ib, 2);
    assert_eq!(
        read_with(&ib, &mut rec, (2, -1), Some(b"K001"), 1, &mut st),
        0
    );

    set_suite_env("COBLANG_SLEEP_SCALE_MS", "1");
    for retry_spec in [
        HirFileRetrySpec::None,
        HirFileRetrySpec::Times(2),
        HirFileRetrySpec::Seconds(1),
        HirFileRetrySpec::Forever,
    ] {
        let lcode = 1 | retry_spec.encode_abi_bits();
        let _ignored = read_with(&ia, &mut rec, (2, -1), Some(b"K001"), lcode, &mut st);
        assert_eq!(&st, FileStatusKind::RecordLocked51.code().as_bytes());
    }
    assert_eq!(fio::file_unlock(Some(&ib), Some(&mut st), 0), 0);

    set_suite_env("COBLANG_SLEEP_SCALE_MS", "25");
    for retry_spec in [
        HirFileRetrySpec::Times(20),
        HirFileRetrySpec::Seconds(4),
        HirFileRetrySpec::Forever,
    ] {
        let ib_cl = ib.clone();
        let (tx_locked, rx_locked) = mpsc::channel::<()>();
        let unlocker = thread::spawn(move || {
            let mut w_st = [0_u8; 2];
            let mut w_rec = [0_u8; 8];
            open_ok(&ib_cl, 2);
            let _ignored = read_with(&ib_cl, &mut w_rec, (2, -1), Some(b"K001"), 1, &mut w_st);
            let _ignored = tx_locked.send(());
            thread::sleep(Duration::from_millis(8));
            let _ignored = fio::file_unlock(Some(&ib_cl), Some(&mut w_st), 0);
            close_ok(&ib_cl);
        });
        let _ignored = rx_locked.recv();
        let lcode = 1 | retry_spec.encode_abi_bits();
        let _ignored = read_with(&ia, &mut rec, (2, -1), Some(b"K001"), lcode, &mut st);
        let _ignored = unlocker.join();
        assert_eq!(&st, b"00");
        assert_eq!(fio::file_unlock(Some(&ia), Some(&mut st), 0), 0);
    }
    unset_suite_env("COBLANG_SLEEP_SCALE_MS");
    close_all_open_connectors();

    fs::remove_dir_all(&dir)?;
    Ok(())
}
