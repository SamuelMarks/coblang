//! Modularized integration tests for `fileio_sort_abi_suite`.

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{OverpunchDialect, PackedSignPolicy};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DynamicOdoPresence, FloatBinaryWidth,
    FloatDecimalWidth, HirAltKeySuppression, HirDisplayStyle, HirDuplicateKeyPolicy,
    HirFileAccessMode, HirFileLockMode, HirFileOptionality, HirFileOrganization, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat, HirSortDirection, HirType, JustifiedSpec,
    NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_pic::MoveFieldDesc;
use coblang_rt::{
    cob_tidy,
    fileio_abi::{
        INLINE_FLAG_HAS_NOT_ON, INLINE_FLAG_HAS_ON, close_all_open_connectors,
        coblang_rt_decl_enter, coblang_rt_decl_leave, coblang_rt_file_close,
        coblang_rt_file_delete, coblang_rt_file_delete_physical, coblang_rt_file_fatal_abort,
        coblang_rt_file_last_linage_counter, coblang_rt_file_last_rec_len,
        coblang_rt_file_last_rel_key, coblang_rt_file_open, coblang_rt_file_read,
        coblang_rt_file_rewrite, coblang_rt_file_set_linage, coblang_rt_file_start,
        coblang_rt_file_unlock, coblang_rt_file_write, set_suppress_fatal_exit_for_tests,
    },
    sort_abi::{
        SORT_FLAG_DUPLICATES_IN_ORDER, SORT_FLAG_IS_MERGE, SORT_RETURN_ABORTED, SORT_RETURN_AT_END,
        coblang_rt_sort_begin, coblang_rt_sort_begin_merge_stream,
        coblang_rt_sort_drain_giving_connector, coblang_rt_sort_end, coblang_rt_sort_finish_input,
        coblang_rt_sort_pump_using_connector, coblang_rt_sort_release, coblang_rt_sort_return,
        reset_all_sort_sessions,
    },
};
use coblang_rt_core::{
    desc_codec::{
        DecodedTableSortPlan, RuntimeFieldSpec, RuntimeTableSortKey, encode_table_sort_plan,
    },
    fileio_wire::{
        DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
        FileConnectorWireSpec, POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END,
        POST_IO_FIRE_AT_EOP, POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END,
        POST_IO_FIRE_NOT_AT_EOP, POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_FILE,
        POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO, POST_IO_INVOKE_DECL_OUTPUT, WireAltKey,
        WireAssignKind, WireConnectorIdentity, encode_file_connector_spec,
    },
};
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

/// Shared helper slice `helpers_ext_1`.
mod helpers_ext_1;
use self::helpers_ext_1::*;
/// Shared helper slice `helpers_ext_2`.
mod helpers_ext_2;
use self::helpers_ext_2::*;
/// Child test slice `fileio_isam_crc_and_keys_abi`.
mod fileio_isam_crc_and_keys_abi;
/// Child test slice `fileio_sort_teardown_and_guards`.
mod fileio_sort_teardown_and_guards;

/// Monotonic nonce for isolated per-test scratch directories.
static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

use crate::common_locks::GLOBAL_RT_ABI_LOCK as ABI_TEST_LOCK;

/// Acquires [`ABI_TEST_LOCK`] for sort/fileio ABI tests.
fn lock_abi_test() -> std::sync::MutexGuard<'static, ()> {
    ABI_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Creates a fresh isolated temporary directory for one test while holding [`ABI_TEST_LOCK`].
///
/// # Arguments
///
/// * `tag` - Test `&str` tag argument.
///
/// # Errors
///
/// Returns `Err(std::sync::MutexGuard<'static, ()>))` when validation, decoding, or execution fails.
fn fresh_dir(tag: &str) -> Result<(PathBuf, std::sync::MutexGuard<'static, ()>)> {
    let guard = lock_abi_test();
    let n = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("coblang-m14-abi-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok((dir, guard))
}

/// Builds a baseline [`FileConnectorWireSpec`].
///
/// # Arguments
///
/// * `unit` - Test `u32` unit argument.
/// * `fc` - Test `u32` fc argument.
/// * `org` - Test `HirFileOrganization` org argument.
/// * `path` - Test `&str` path argument.
fn base_spec(unit: u32, fc: u32, org: HirFileOrganization, path: &str) -> FileConnectorWireSpec {
    FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: unit,
            owner_fc: fc,
        },
        file_name: format!("F-{unit}-{fc}"),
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
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    }
}

/// Exercises `LINAGE` `WRITE` `EOP` / page-advance modes and `CLOSE` reel dispositions on an open sequential file.
///
/// # Arguments
///
/// * `sb` - Encoded [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_seq_linage_writes_and_close(sb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_set_linage(sb.as_ptr(), sb.len(), 4, 3, 1, 1);
        let _ignored = coblang_rt_file_set_linage(sb.as_ptr(), sb.len(), 0, 0, 0, 0);
        let eop_flags = INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON;
        let r1 = coblang_rt_file_write(
            sb.as_ptr(),
            sb.len(),
            b"LINE0001".as_ptr(),
            8,
            0,
            0,
            0,
            1,
            eop_flags,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(r1, POST_IO_FIRE_NOT_AT_EOP);

        let r2 = coblang_rt_file_write(
            sb.as_ptr(),
            sb.len(),
            b"LINE0002".as_ptr(),
            8,
            2,
            2,
            0,
            1,
            eop_flags,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(r2, POST_IO_FIRE_AT_EOP);

        for ak in [1, 3, 4] {
            let _ignored = coblang_rt_file_write(
                sb.as_ptr(),
                sb.len(),
                b"LINEPAGE".as_ptr(),
                8,
                ak,
                1,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }

        assert_eq!(
            coblang_rt_file_close(sb.as_ptr(), sb.len(), 3, st.as_mut_ptr(), 0),
            POST_IO_CONTINUE
        );
        assert_eq!(&st, b"07");
        assert_eq!(
            coblang_rt_file_close(sb.as_ptr(), sb.len(), 2, st.as_mut_ptr(), 0),
            POST_IO_CONTINUE
        );
        assert_eq!(&st, b"07");
    }
}

/// Exercises `I-O` `READ`, `REWRITE`, `DELETE` (`"49"`), `CLOSE WITH LOCK`, and `DELETE FILE` (`"38"`).
///
/// # Arguments
///
/// * `bsb` - Encoded binary sequential [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_seq_binary_io_and_lock(bsb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let mut buf = [0_u8; 8];
        let read_rc = coblang_rt_file_read(
            bsb.as_ptr(),
            bsb.len(),
            buf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(read_rc, POST_IO_FIRE_NOT_AT_END);
        assert_eq!(&buf, b"ABCDEFGH");
        assert_eq!(coblang_rt_file_last_rec_len(), 8);

        let rewrite_rc = coblang_rt_file_rewrite(
            bsb.as_ptr(),
            bsb.len(),
            b"12345678".as_ptr(),
            8,
            0,
            INLINE_FLAG_HAS_NOT_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(rewrite_rc, POST_IO_FIRE_NOT_INVALID_KEY);

        let del_rec_rc = coblang_rt_file_delete(
            bsb.as_ptr(),
            bsb.len(),
            buf.as_ptr(),
            8,
            0,
            0,
            st.as_mut_ptr(),
            DECL_MASK_IO,
        );
        assert_eq!(del_rec_rc, POST_IO_INVOKE_DECL_IO);
        assert_eq!(&st, b"49");

        let r_eof = coblang_rt_file_read(
            bsb.as_ptr(),
            bsb.len(),
            buf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(r_eof, POST_IO_FIRE_AT_END);

        let _ignored = coblang_rt_file_close(bsb.as_ptr(), bsb.len(), 1, st.as_mut_ptr(), 0);
        let del_file_rc = coblang_rt_file_delete_physical(
            bsb.as_ptr(),
            bsb.len(),
            ptr::null(),
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(del_file_rc, POST_IO_FIRE_INVALID_KEY);
        assert_eq!(&st, b"38");
    }
}

/// Verifies writing to an already-exited bidirectional pipe child never triggers `SIGPIPE`
/// even when `SIGPIPE` is set to `SIG_DFL` (as configured by `cob_init`).
///
/// # Arguments
///
/// * `lsb` - Encoded `LINE SEQUENTIAL` [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Direct POSIX `signal` setup and `coblang_rt_file_*` C-ABI harness calls."
)]
fn verify_dead_bidi_pipe_ignores_sigpipe(lsb: &[u8]) {
    let mut st = *b"00";
    let dead_bidi_cmd = if cfg!(windows) {
        String::from("| exit /b 0")
    } else {
        String::from("| sh -c 'exit 0'")
    };
    // SAFETY: All slice/buffer pointers passed to `coblang_rt_file_*` are valid in-bounds locals;
    // on Unix `signal(13, 0)` temporarily sets `SIGPIPE` to `SIG_DFL` and restores it afterward.
    unsafe {
        #[cfg(unix)]
        let prev = {
            unsafe extern "C" {
                /// Installs a POSIX signal disposition for `sig`, returning the prior handler word.
                ///
                /// # Arguments
                ///
                /// * `sig` - POSIX signal number.
                /// * `handler` - Handler address or `SIG_DFL` (`0`) / `SIG_IGN` (`1`).
                fn signal(sig: core::ffi::c_int, handler: usize) -> usize;
            }
            signal(13, 0)
        };
        let rc_bidi = coblang_rt_file_open(
            lsb.as_ptr(),
            lsb.len(),
            dead_bidi_cmd.as_ptr(),
            dead_bidi_cmd.len(),
            2,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(rc_bidi, POST_IO_CONTINUE);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let wrc_bidi = coblang_rt_file_write(
            lsb.as_ptr(),
            lsb.len(),
            b"001             ".as_ptr(),
            16,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(wrc_bidi, POST_IO_CONTINUE);
        assert_eq!(&st, b"00");
        let mut eof_buf = [b' '; 16];
        let _ignored = coblang_rt_file_read(
            lsb.as_ptr(),
            lsb.len(),
            eof_buf.as_mut_ptr(),
            16,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"10");
        let _ignored = coblang_rt_file_close(lsb.as_ptr(), lsb.len(), 0, st.as_mut_ptr(), 0);
        #[cfg(unix)]
        {
            unsafe extern "C" {
                /// Restores the prior POSIX signal disposition for `sig`.
                ///
                /// # Arguments
                ///
                /// * `sig` - POSIX signal number.
                /// * `handler` - Prior handler word.
                fn signal(sig: core::ffi::c_int, handler: usize) -> usize;
            }
            let _ignored = signal(13, prev);
        }
    }
}

/// Exercises `RELATIVE` `I-O` `START FIRST`/`LAST`, `READ PREVIOUS`, and `UNLOCK`.
///
/// # Arguments
///
/// * `rsb` - Encoded relative [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_relative_dynamic_io_ops(rsb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb.as_ptr(),
            rsb.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_start(
            rsb.as_ptr(),
            rsb.len(),
            ptr::null(),
            0,
            5,
            0,
            ptr::null(),
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        let mut rbuf = [0_u8; 8];
        let _ignored = coblang_rt_file_read(
            rsb.as_ptr(),
            rsb.len(),
            rbuf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            1,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&rbuf, b"SLOT0002");
        assert_eq!(coblang_rt_file_last_rel_key(), 2);
        let _ignored = coblang_rt_file_unlock(rsb.as_ptr(), rsb.len(), st.as_mut_ptr(), 0);
        assert_eq!(&st, b"00");
    }
    exercise_relative_random_rewrite_delete_close(rsb);
}

/// Exercises `RELATIVE` `START LAST`, `READ PREVIOUS`, random `READ`, `REWRITE`, `DELETE`, and `CLOSE`.
///
/// # Arguments
///
/// * `rsb` - Encoded relative [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_relative_random_rewrite_delete_close(rsb: &[u8]) {
    let mut st = *b"00";
    let mut rbuf = [0_u8; 8];
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_start(
            rsb.as_ptr(),
            rsb.len(),
            ptr::null(),
            0,
            6,
            0,
            ptr::null(),
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_read(
            rsb.as_ptr(),
            rsb.len(),
            rbuf.as_mut_ptr(),
            8,
            1,
            0,
            ptr::null(),
            0,
            0,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&rbuf, b"SLOT0005");
        let _ignored = coblang_rt_file_read(
            rsb.as_ptr(),
            rsb.len(),
            rbuf.as_mut_ptr(),
            8,
            2,
            0,
            ptr::null(),
            0,
            5,
            3,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&rbuf, b"SLOT0005");
        let _ignored = coblang_rt_file_rewrite(
            rsb.as_ptr(),
            rsb.len(),
            b"UPD00005".as_ptr(),
            8,
            5,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_delete(
            rsb.as_ptr(),
            rsb.len(),
            rbuf.as_ptr(),
            8,
            5,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_close(rsb.as_ptr(), rsb.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Exercises ISAM `I-O` `READ` on suppressed key (`"23"`) and `START` positioning.
///
/// # Arguments
///
/// * `isb` - Encoded indexed [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_isam_dynamic_io_ops(isb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let mut rbuf = [0_u8; 8];
        let sup_rd = coblang_rt_file_read(
            isb.as_ptr(),
            isb.len(),
            rbuf.as_mut_ptr(),
            8,
            2,
            1,
            b"****".as_ptr(),
            4,
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(sup_rd, POST_IO_FIRE_INVALID_KEY);
        assert_eq!(&st, b"23");

        let _ignored = coblang_rt_file_start(
            isb.as_ptr(),
            isb.len(),
            rbuf.as_ptr(),
            8,
            2,
            1,
            b"    ".as_ptr(),
            4,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_read(
            isb.as_ptr(),
            isb.len(),
            rbuf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&rbuf, b"0003AAAA");
    }
    exercise_isam_rewrite_delete_close(isb);
}

/// Exercises ISAM `START FIRST`/`LAST`, `REWRITE`, `DELETE`, and `CLOSE`.
///
/// # Arguments
///
/// * `isb` - Encoded indexed [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_isam_rewrite_delete_close(isb: &[u8]) {
    let mut st = *b"00";
    let rbuf = *b"0003AAAA";
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        for sk in [5, 6] {
            let _ignored = coblang_rt_file_start(
                isb.as_ptr(),
                isb.len(),
                rbuf.as_ptr(),
                8,
                sk,
                0,
                ptr::null(),
                0,
                0,
                INLINE_FLAG_HAS_ON,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }
        let _ignored = coblang_rt_file_rewrite(
            isb.as_ptr(),
            isb.len(),
            b"0003BBBB".as_ptr(),
            8,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_delete(
            isb.as_ptr(),
            isb.len(),
            b"0003BBBB".as_ptr(),
            8,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_close(isb.as_ptr(), isb.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Verifies CRC32 corruption status `"30"`, fatal abort, and physical `DELETE FILE` on `isb`.
///
/// # Arguments
///
/// * `isb` - Encoded indexed [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn verify_corrupted_isam_and_physical_delete(isb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let corrupt_rc = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            DECL_MASK_FILE,
        );
        assert_eq!(corrupt_rc, POST_IO_INVOKE_DECL_FILE);
        assert_eq!(&st, b"30");

        let fatal_rc = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
        );
        assert_eq!(fatal_rc, POST_IO_FATAL_ABORT);
        set_suppress_fatal_exit_for_tests(true);
        assert_eq!(coblang_rt_file_fatal_abort(isb.as_ptr(), isb.len()), 1);
        set_suppress_fatal_exit_for_tests(false);

        let del_ok = coblang_rt_file_delete_physical(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(del_ok, POST_IO_FIRE_NOT_INVALID_KEY);
        assert_eq!(&st, b"00");
        let del_miss = coblang_rt_file_delete_physical(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            0,
            st.as_mut_ptr(),
            DECL_MASK_EXTEND,
        );
        assert_eq!(del_miss, POST_IO_CONTINUE);
        assert_eq!(&st, b"35");
    }
}

/// Builds a [`RuntimeTableSortKey`] helper for `sort_abi` type-mapping tests.
///
/// # Arguments
///
/// * `offset` - Test `u32` offset argument.
/// * `len` - Test `u32` len argument.
/// * `dir` - Test `HirSortDirection` dir argument.
/// * `ty` - Test `HirType` ty argument.
/// * `overpunch` - Test `OverpunchDialect` overpunch argument.
const fn make_sort_key(
    offset: u32,
    len: u32,
    dir: HirSortDirection,
    ty: HirType,
    overpunch: OverpunchDialect,
) -> RuntimeTableSortKey {
    RuntimeTableSortKey {
        direction: dir,
        rel_offset: offset,
        byte_len: len,
        spec: RuntimeFieldSpec {
            desc: MoveFieldDesc {
                ty,
                overpunch,
                decimal_char: b'.',
                currency_symbol: '$',
                display_style: HirDisplayStyle::IsoPicWidth,
            },
            packed_sign_rule: PackedSignPolicy::Gnu,
        },
    }
}

/// Appends float, decimal-float, national, and group sort keys onto `rich_keys`.
///
/// # Arguments
///
/// * `rich_keys` - Target [`RuntimeTableSortKey`] vector.
fn append_rich_float_and_group_keys(rich_keys: &mut Vec<RuntimeTableSortKey>) {
    rich_keys.extend([
        make_sort_key(
            23,
            16,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            39,
            8,
            HirSortDirection::Ascending,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            47,
            16,
            HirSortDirection::Ascending,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            63,
            4,
            HirSortDirection::Ascending,
            HirType::National {
                char_len: 2,
                justified: JustifiedSpec::Left,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            67,
            5,
            HirSortDirection::Ascending,
            HirType::Group {
                static_byte_len: 5,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            OverpunchDialect::EbcdicIbm,
        ),
    ]);
}

/// Builds the 10-key rich [`DecodedTableSortPlan`] covering packed, binary, index, float, national, and group keys.
///
/// # Arguments
///
/// * `d4` - Four-digit [`DigitCount`].
/// * `d5` - Five-digit [`DigitCount`].
fn build_rich_sort_plan_bytes(d4: DigitCount, d5: DigitCount) -> Vec<u8> {
    let mut rich_keys = vec![
        make_sort_key(
            0,
            3,
            HirSortDirection::Ascending,
            HirType::PackedDecimal {
                digits: d5,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            OverpunchDialect::EbcdicIbm,
        ),
        make_sort_key(
            3,
            4,
            HirSortDirection::Ascending,
            HirType::BinaryInt {
                byte_width: 4,
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                endian: BinaryEndianness::BigEndian,
                trunc: TruncationPolicy::TruncateToPic,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            7,
            4,
            HirSortDirection::Ascending,
            HirType::Index,
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            11,
            4,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            15,
            8,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            OverpunchDialect::AsciiGnu,
        ),
    ];
    append_rich_float_and_group_keys(&mut rich_keys);
    encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 72,
        collating_ranks: None,
        keys: rich_keys,
    })
}

/// Builds zoned and packed decimal sort keys covering all sign and COMP-6 modes.
///
/// # Arguments
///
/// * `d4` - Four-digit [`DigitCount`].
fn build_zoned_packed_edge_keys(d4: DigitCount) -> Vec<RuntimeTableSortKey> {
    vec![
        make_sort_key(
            0,
            4,
            HirSortDirection::Ascending,
            HirType::ZonedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedLeading,
                blank_zero: BlankZeroSpec::BlankWhenZero,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            4,
            4,
            HirSortDirection::Ascending,
            HirType::ZonedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            8,
            5,
            HirSortDirection::Ascending,
            HirType::ZonedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::SeparateLeading,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            13,
            5,
            HirSortDirection::Ascending,
            HirType::ZonedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::SeparateTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            18,
            3,
            HirSortDirection::Ascending,
            HirType::ZonedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            21,
            2,
            HirSortDirection::Ascending,
            HirType::PackedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                unsigned_comp6: Comp6Mode::UnsignedComp6,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            23,
            3,
            HirSortDirection::Ascending,
            HirType::PackedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            26,
            5,
            HirSortDirection::Ascending,
            HirType::PackedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            OverpunchDialect::AsciiGnu,
        ),
    ]
}

/// Custom `-fcallfh` stub leaving `FCD3.openMode` open (`0x00`) on `CLOSE` (`0xFA80`) and closed (`0x80`) on `OPEN`.
///
/// # Arguments
///
/// * `opcode_ptr` - 2-byte `[hi, lo]` opcode buffer.
/// * `fcd_ptr` - 216-byte `FCD3` buffer.
///
/// # Safety
///
/// `opcode_ptr` must reference `2` readable bytes and `fcd_ptr` must reference `216` writable `FCD3` bytes.
#[expect(unsafe_code, reason = "C-ABI `-fcallfh` callback for branch coverage.")]
unsafe extern "C" fn custom_keep_open_callfh(opcode_ptr: *const u8, fcd_ptr: *mut u8) -> i32 {
    // SAFETY: Caller supplies 2 opcode bytes and 216 FCD3 bytes.
    let op = unsafe { core::slice::from_raw_parts(opcode_ptr, 2) };
    // SAFETY: Caller supplies mutable 216-byte FCD3 buffer.
    let fcd = unsafe { core::slice::from_raw_parts_mut(fcd_ptr, 216) };
    if op == [0xFA, 0x80] {
        fcd.get_mut(7).into_iter().for_each(|b| *b = 0x00);
        fcd.get_mut(0..2)
            .into_iter()
            .for_each(|s| s.copy_from_slice(b"00"));
    } else {
        fcd.get_mut(7).into_iter().for_each(|b| *b = 0x80);
        fcd.get_mut(0..2)
            .into_iter()
            .for_each(|s| s.copy_from_slice(b"35"));
    }
    0
}
