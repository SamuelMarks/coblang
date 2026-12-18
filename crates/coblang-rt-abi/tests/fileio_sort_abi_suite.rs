//! Comprehensive C-ABI integration & branch-coverage tests for `coblang_rt::fileio_abi` (`M14`/`M15`)
//! and `coblang_rt::sort_abi` (`M16`), including simulated ISAM B+Tree page CRC32 corruption (`"30"`).

use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Monotonic nonce for isolated per-test scratch directories.
static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Process-wide test mutex serializing shared `FILEIO_STATE` / `ACTIVE_SORT_SESSIONS` C-ABI tests.
static ABI_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// Exercises `SEQUENTIAL` `LINAGE`, `ADVANCING`, `CLOSE` reel/no-rewind dispositions, and `DECLARATIVES`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sequential_linage_and_declaratives_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("seq-lin")?;
    let p_seq = dir.join("seq.dat");
    let mut spec = base_spec(
        1,
        1,
        HirFileOrganization::Sequential,
        p_seq.to_str().unwrap_or("seq.dat"),
    );
    spec.print_mode = HirPrintAdvancingMode::LineAdvancing;
    let sb = encode_file_connector_spec(&spec);
    let mut st = *b"00";

    assert_eq!(coblang_rt_decl_enter(1, 10), 1);
    assert_eq!(coblang_rt_decl_enter(1, 10), 0);
    assert_eq!(coblang_rt_decl_leave(1, 10), 0);
    assert_eq!(coblang_rt_decl_enter(1, 10), 1);
    assert_eq!(coblang_rt_decl_leave(1, 10), 0);

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let rc_miss = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            DECL_MASK_INPUT,
        );
        assert_eq!(rc_miss, POST_IO_INVOKE_DECL_INPUT);
        assert_eq!(&st, b"35");

        let rc_open = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            1,
            0,
            4,
            3,
            1,
            1,
            st.as_mut_ptr(),
            DECL_MASK_FILE,
        );
        assert_eq!(rc_open, POST_IO_CONTINUE);
        assert_eq!(&st, b"00");
        assert_eq!(coblang_rt_file_last_linage_counter(), 1);

        let rc_dup = coblang_rt_file_open(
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
            DECL_MASK_OUTPUT,
        );
        assert_eq!(rc_dup, POST_IO_INVOKE_DECL_OUTPUT);
        assert_eq!(&st, b"41");
    }
    exercise_seq_linage_writes_and_close(&sb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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

/// Exercises raw binary `SEQUENTIAL` `READ`, `REWRITE`, `DELETE` (`"49"`), `CLOSE WITH LOCK`, and `DELETE FILE` (`"38"`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sequential_binary_rewrite_and_close_with_lock_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("seq-bin")?;
    let p_bin = dir.join("bin.dat");
    let bin_spec = base_spec(
        1,
        2,
        HirFileOrganization::Sequential,
        p_bin.to_str().unwrap_or("bin.dat"),
    );
    let bsb = encode_file_connector_spec(&bin_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            bsb.as_ptr(),
            bsb.len(),
            ptr::null(),
            0,
            1,
            1,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"07");
        let _ignored = coblang_rt_file_write(
            bsb.as_ptr(),
            bsb.len(),
            b"ABCDEFGH".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(bsb.as_ptr(), bsb.len(), 0, st.as_mut_ptr(), 0);
        let _ignored = coblang_rt_file_open(
            bsb.as_ptr(),
            bsb.len(),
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
    }
    exercise_seq_binary_io_and_lock(&bsb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `LINE SEQUENTIAL` `< cmd` input and `> cmd` output shell pipes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn line_sequential_pipes_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("lspipe")?;
    let pipe_target = dir.join("piped_out.txt");
    let mut ls_spec = base_spec(2, 1, HirFileOrganization::LineSequential, "");
    ls_spec.assign = WireAssignKind::DynamicBuffer;
    ls_spec.record_format = HirRecordFormat::Varying;
    ls_spec.min_record_bytes = 1;
    ls_spec.max_record_bytes = 32;
    let lsb = encode_file_connector_spec(&ls_spec);
    let mut st = *b"00";
    #[cfg(windows)]
    let out_cmd = format!(r#"> findstr "^" > "{}""#, pipe_target.display());
    #[cfg(not(windows))]
    let out_cmd = format!("> cat > '{}'", pipe_target.display());

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let rc = coblang_rt_file_open(
            lsb.as_ptr(),
            lsb.len(),
            out_cmd.as_ptr(),
            out_cmd.len(),
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(rc, POST_IO_CONTINUE);
        let _ignored = coblang_rt_file_write(
            lsb.as_ptr(),
            lsb.len(),
            b"HELLO PIPE   ".as_ptr(),
            13,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(lsb.as_ptr(), lsb.len(), 0, st.as_mut_ptr(), 0);
    }
    assert_eq!(fs::read_to_string(&pipe_target)?.trim(), "HELLO PIPE");

    #[cfg(windows)]
    let in_cmd = String::from("< echo FROM_PIPE");
    #[cfg(not(windows))]
    let in_cmd = String::from(
        "< printf 'FROM_PIPE
'",
    );
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let rc = coblang_rt_file_open(
            lsb.as_ptr(),
            lsb.len(),
            in_cmd.as_ptr(),
            in_cmd.len(),
            0,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(rc, POST_IO_CONTINUE);
        let mut buf = [b'?'; 16];
        let _ignored = coblang_rt_file_read(
            lsb.as_ptr(),
            lsb.len(),
            buf.as_mut_ptr(),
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
        assert_eq!(&buf, b"FROM_PIPE       ");
        let _ignored = coblang_rt_file_close(lsb.as_ptr(), lsb.len(), 0, st.as_mut_ptr(), 0);
    }
    verify_dead_bidi_pipe_ignores_sigpipe(&lsb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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

/// Exercises `RELATIVE` dynamic I/O, digit-capacity overflow (`"24"`), `START FIRST`/`LAST`, `READ PREVIOUS`, and `UNLOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn relative_dynamic_and_overflow_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("rel")?;
    let p_rel = dir.join("rel.dat");
    let mut rel_spec = base_spec(
        2,
        2,
        HirFileOrganization::Relative,
        p_rel.to_str().unwrap_or("rel.dat"),
    );
    rel_spec.access_mode = HirFileAccessMode::Dynamic;
    rel_spec.relative_key_digits = 1;
    let rsb = encode_file_connector_spec(&rel_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb.as_ptr(),
            rsb.len(),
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
        let _ignored = coblang_rt_file_write(
            rsb.as_ptr(),
            rsb.len(),
            b"SLOT0002".as_ptr(),
            8,
            0,
            0,
            2,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_write(
            rsb.as_ptr(),
            rsb.len(),
            b"SLOT0005".as_ptr(),
            8,
            0,
            0,
            5,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        let ovf = coblang_rt_file_write(
            rsb.as_ptr(),
            rsb.len(),
            b"SLOT0010".as_ptr(),
            8,
            0,
            0,
            10,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(ovf, POST_IO_FIRE_INVALID_KEY);
        assert_eq!(&st, b"24");
        let _ignored = coblang_rt_file_close(rsb.as_ptr(), rsb.len(), 0, st.as_mut_ptr(), 0);
    }
    exercise_relative_dynamic_io_ops(&rsb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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

/// Exercises `INDEXED` ISAM `SUPPRESS WHEN ALL '*'`, `START FIRST`/`LAST`, `REWRITE`, and `DELETE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn isam_suppress_when_and_dynamic_ops_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("isam")?;
    let p_idx = dir.join("cust.idx");
    let mut idx_spec = base_spec(
        3,
        1,
        HirFileOrganization::Indexed,
        p_idx.to_str().unwrap_or("cust.idx"),
    );
    idx_spec.access_mode = HirFileAccessMode::Dynamic;
    idx_spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    idx_spec.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: Some(HirAltKeySuppression::WhenAllByte(b'*')),
    }];
    let isb = encode_file_connector_spec(&idx_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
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
        for rec in [b"0001****", b"0002****", b"0003AAAA"] {
            let _ignored = coblang_rt_file_write(
                isb.as_ptr(),
                isb.len(),
                rec.as_ptr(),
                8,
                0,
                0,
                0,
                2,
                INLINE_FLAG_HAS_ON,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }
        let dup_rc = coblang_rt_file_write(
            isb.as_ptr(),
            isb.len(),
            b"0004AAAA".as_ptr(),
            8,
            0,
            0,
            0,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(dup_rc, POST_IO_FIRE_INVALID_KEY);
        assert_eq!(&st, b"22");
        let _ignored = coblang_rt_file_close(isb.as_ptr(), isb.len(), 0, st.as_mut_ptr(), 0);
    }
    exercise_isam_dynamic_io_ops(&isb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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

/// Exercises simulated ISAM B+Tree page CRC32 corruption (`"30"`), fatal abort, and physical `DELETE FILE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn isam_corrupted_page_crc32_and_physical_delete_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("isam-crc")?;
    let p_idx = dir.join("corrupt.idx");
    let mut idx_spec = base_spec(
        3,
        2,
        HirFileOrganization::Indexed,
        p_idx.to_str().unwrap_or("corrupt.idx"),
    );
    idx_spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    let isb = encode_file_connector_spec(&idx_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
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
        let _ignored = coblang_rt_file_write(
            isb.as_ptr(),
            isb.len(),
            b"0001DATA".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(isb.as_ptr(), isb.len(), 0, st.as_mut_ptr(), 0);
    }
    let mut raw_pages = fs::read(&p_idx)?;
    if let Some(byte_slot) = raw_pages.get_mut(24) {
        *byte_slot ^= 0xFF;
    }
    fs::write(&p_idx, &raw_pages)?;
    verify_corrupted_isam_and_physical_delete(&isb);
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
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

/// Exercises `SORT` (with `DUPLICATES IN ORDER`) and `MERGE` (with custom reverse collation) C-ABI.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_and_merge_execution_abi() -> Result<()> {
    let _guard = lock_abi_test();
    let d4 = DigitCount::try_new(4)?;
    let keys = vec![
        make_sort_key(
            0,
            4,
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
            4,
            4,
            HirSortDirection::Descending,
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
            OverpunchDialect::AsciiGnu,
        ),
    ];
    let plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys,
    });

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_sort_*` are valid in-bounds locals.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(
                plan.as_ptr(),
                plan.len(),
                6,
                8,
                SORT_FLAG_DUPLICATES_IN_ORDER
            ),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"0020BB".as_ptr(), 6, 0), 0);
        assert_eq!(
            coblang_rt_sort_release(b"0010AAAA_EXTRA".as_ptr(), 14, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"0020ZZZZ".as_ptr(), 8, 0), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);

        let mut out = [0_u8; 8];
        assert_eq!(coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0), 8);
        assert_eq!(&out, b"0010AAAA");
        assert_eq!(coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0), 8);
        assert_eq!(&out, b"0020ZZZZ");
        assert_eq!(coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0), 6);
        assert_eq!(&out, b"0020BB  ");
        assert_eq!(
            coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0),
            SORT_RETURN_AT_END
        );
        assert_eq!(coblang_rt_sort_end(), 0);

        let mut rev_ranks = [0_u8; 256];
        for (i, slot) in rev_ranks.iter_mut().enumerate() {
            *slot = u8::try_from(255 - i).unwrap_or(0);
        }
        let merge_plan = encode_table_sort_plan(&DecodedTableSortPlan {
            stride: 4,
            collating_ranks: Some(rev_ranks),
            keys: Vec::new(),
        });
        assert_eq!(
            coblang_rt_sort_begin(
                merge_plan.as_ptr(),
                merge_plan.len(),
                4,
                4,
                SORT_FLAG_IS_MERGE
            ),
            0
        );
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 0);
        assert_eq!(coblang_rt_sort_release(b"ZZZZ".as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_sort_release(b"BBBB".as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 0);
        assert_eq!(coblang_rt_sort_release(b"MMMM".as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);

        let mut m4 = [0_u8; 4];
        assert_eq!(coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0), 4);
        assert_eq!(&m4, b"ZZZZ");
        assert_eq!(coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0), 4);
        assert_eq!(&m4, b"MMMM");
        assert_eq!(coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0), 4);
        assert_eq!(&m4, b"BBBB");
        assert_eq!(coblang_rt_sort_end(), 0);
    }
    Ok(())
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

/// Exercises all `SortKeyType` numeric/float/national arms, `SORT-RETURN = 16` early abort, and session teardown.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_all_key_types_and_abort_abi() -> Result<()> {
    let _guard = lock_abi_test();
    let d4 = DigitCount::try_new(4)?;
    let d5 = DigitCount::try_new(5)?;
    let rich_plan = build_rich_sort_plan_bytes(d4, d5);

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_sort_*` are valid in-bounds locals.
    unsafe {
        let mut m4 = [0_u8; 4];
        assert_eq!(
            coblang_rt_sort_begin(rich_plan.as_ptr(), rich_plan.len(), 72, 72, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"X".as_ptr(), 1, 16), 16);
        assert_eq!(coblang_rt_sort_finish_input(16), 16);
        assert_eq!(
            coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 16),
            SORT_RETURN_ABORTED
        );
        assert_eq!(coblang_rt_sort_end(), 16);

        assert_eq!(coblang_rt_sort_begin(b"bad".as_ptr(), 3, 4, 4, 0), 16);
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 16);
        assert_eq!(coblang_rt_sort_release(b"X".as_ptr(), 1, 0), 16);
        assert_eq!(coblang_rt_sort_finish_input(0), 16);
        assert_eq!(
            coblang_rt_sort_return(ptr::null_mut(), 4, 32, 0),
            SORT_RETURN_ABORTED
        );
        assert_eq!(
            coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0),
            SORT_RETURN_ABORTED
        );
        assert_eq!(coblang_rt_sort_end(), 16);

        let _ignored = coblang_rt_sort_begin(rich_plan.as_ptr(), rich_plan.len(), 72, 72, 0);
        reset_all_sort_sessions();
        cob_tidy();
    }
    Ok(())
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

/// Appends binary, float, national, and index edge-width sort keys onto `keys`.
///
/// # Arguments
///
/// * `keys` - Target [`RuntimeTableSortKey`] vector to extend.
/// * `d4` - Four-digit [`DigitCount`].
fn append_binary_float_edge_keys(keys: &mut Vec<RuntimeTableSortKey>, d4: DigitCount) {
    keys.extend([
        make_sort_key(
            31,
            4,
            HirSortDirection::Ascending,
            HirType::BinaryInt {
                byte_width: 4,
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            35,
            3,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            38,
            3,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            41,
            3,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            44,
            3,
            HirSortDirection::Ascending,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            47,
            3,
            HirSortDirection::Ascending,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            50,
            3,
            HirSortDirection::Ascending,
            HirType::National {
                char_len: 1,
                justified: JustifiedSpec::Left,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            53,
            17,
            HirSortDirection::Ascending,
            HirType::Index,
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            70,
            2,
            HirSortDirection::Ascending,
            HirType::BinaryInt {
                byte_width: 4,
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            },
            OverpunchDialect::AsciiGnu,
        ),
    ]);
}

/// Covers remaining `sort_abi` state-machine errors, null pointers, short-record padding, and sign/width variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_abi_edge_cases_and_all_sign_modes() -> Result<()> {
    let _guard = lock_abi_test();
    let d4 = DigitCount::try_new(4)?;
    let mut keys = build_zoned_packed_edge_keys(d4);
    append_binary_float_edge_keys(&mut keys, d4);
    let plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 72,
        collating_ranks: None,
        keys,
    });
    let oob_plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: vec![make_sort_key(
            0,
            0,
            HirSortDirection::Ascending,
            HirType::Index,
            OverpunchDialect::AsciiGnu,
        )],
    });

    // SAFETY: Intentional null-pointer and state-transition checks on audited C-ABI entrypoints.
    unsafe {
        assert_eq!(coblang_rt_sort_begin(ptr::null(), 4, 8, 8, 0), 16);
        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 8, usize::MAX, 0),
            16
        );
        assert_eq!(
            coblang_rt_sort_begin(oob_plan.as_ptr(), oob_plan.len(), 8, 8, 0),
            16
        );

        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 72, 72, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(ptr::null(), 4, 0), 16);
        assert_eq!(coblang_rt_sort_release(b"AB".as_ptr(), 2, 0), 0);
        let mut buf = [0_u8; 4];
        assert_eq!(
            coblang_rt_sort_return(buf.as_mut_ptr(), 4, 32, 0),
            SORT_RETURN_ABORTED
        );
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 16);
        let _ignored = coblang_rt_sort_end();

        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 72, 72, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"CD".as_ptr(), 2, 0), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        assert_eq!(coblang_rt_sort_return(ptr::null_mut(), 0, 32, 0), 72);
        assert_eq!(coblang_rt_sort_finish_input(0), 16);
        assert_eq!(coblang_rt_sort_release(b"EF".as_ptr(), 2, 0), 16);
        let _ignored = coblang_rt_sort_end();

        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 72, 72, SORT_FLAG_IS_MERGE),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"GH".as_ptr(), 2, 0), 16);
        let _ignored = coblang_rt_sort_end();
    }
    Ok(())
}

/// Verifies null and malformed wire-spec pointer guards across all `coblang_rt_file_*` entrypoints.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn check_fileio_null_and_malformed_specs() {
    let mut buf = [0_u8; 8];
    // SAFETY: Intentional null-pointer and malformed-spec boundary tests across every C-ABI entrypoint.
    unsafe {
        for (sp, sl) in [(ptr::null(), 4_usize), (b"bad".as_ptr(), 3_usize)] {
            assert_eq!(
                coblang_rt_file_open(sp, sl, ptr::null(), 0, 0, 0, 0, 0, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_close(sp, sl, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_read(
                    sp,
                    sl,
                    buf.as_mut_ptr(),
                    8,
                    0,
                    0,
                    ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    0
                ),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_write(sp, sl, buf.as_ptr(), 8, 0, 0, 0, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_rewrite(sp, sl, buf.as_ptr(), 8, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_delete(sp, sl, buf.as_ptr(), 8, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_delete_physical(sp, sl, ptr::null(), 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_start(
                    sp,
                    sl,
                    buf.as_ptr(),
                    8,
                    0,
                    0,
                    ptr::null(),
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    0
                ),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_unlock(sp, sl, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(coblang_rt_file_set_linage(sp, sl, 4, 2, 1, 1), 0);
        }
        set_suppress_fatal_exit_for_tests(true);
        assert_eq!(coblang_rt_file_fatal_abort(ptr::null(), 4), 1);
        set_suppress_fatal_exit_for_tests(false);
    }
}

/// Verifies `SharingMode::ReadOnly` (`"37"`) and `HirFileLockMode::Exclusive` (`"61"`) contention in `dir`.
///
/// # Arguments
///
/// * `dir` - Temporary scratch directory path.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn check_fileio_sharing_and_lock_contention(dir: &std::path::Path) {
    let mut st = *b"00";
    let p_sh = dir.join("shared.dat");
    let mut s1 = base_spec(
        9,
        1,
        HirFileOrganization::Sequential,
        p_sh.to_str().unwrap_or("shared.dat"),
    );
    s1.lock_mode = HirFileLockMode::Exclusive;
    let mut s2 = base_spec(
        9,
        2,
        HirFileOrganization::Sequential,
        p_sh.to_str().unwrap_or("shared.dat"),
    );
    s2.sharing_mode = Some(coblang_hir::HirFileSharingMode::ReadOnly);
    let sb1 = encode_file_connector_spec(&s1);
    let sb2 = encode_file_connector_spec(&s2);

    // SAFETY: Valid local slices/buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            sb2.as_ptr(),
            sb2.len(),
            ptr::null(),
            0,
            1,
            6,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"37");

        let _ignored = coblang_rt_file_open(
            sb1.as_ptr(),
            sb1.len(),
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
        let _ignored = coblang_rt_file_open(
            sb2.as_ptr(),
            sb2.len(),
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
        assert_eq!(&st, b"61");
        let _ignored = coblang_rt_file_delete_physical(
            sb2.as_ptr(),
            sb2.len(),
            ptr::null(),
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"61");
        let _ignored = coblang_rt_file_close(sb1.as_ptr(), sb1.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Writes duplicate alternate keys to `dsb` and asserts status `"02"`.
///
/// # Arguments
///
/// * `dsb` - Encoded duplicate-alt-key [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn check_fileio_dup02_writes(dsb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: Valid local slices/buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            dsb.as_ptr(),
            dsb.len(),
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
        let _ignored = coblang_rt_file_write(
            dsb.as_ptr(),
            dsb.len(),
            b"0001SAME".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            dsb.as_ptr(),
            dsb.len(),
            b"0002SAME".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"02");
        let _ignored = coblang_rt_file_close(dsb.as_ptr(), dsb.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Covers null/invalid wire pointers across all `coblang_rt_file_*` entrypoints, devices, sharing modes, lock contention (`"61"`), and `"02"` duplicates.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn fileio_abi_bad_pointers_devices_locks_and_duplicates() -> Result<()> {
    let (dir, _guard) = fresh_dir("edge")?;
    let mut st = *b"00";
    let mut buf = [0_u8; 8];
    check_fileio_null_and_malformed_specs();
    check_fileio_sharing_and_lock_contention(&dir);

    let p_dup = dir.join("dup02.idx");
    let mut dup_spec = base_spec(
        9,
        3,
        HirFileOrganization::Indexed,
        p_dup.to_str().unwrap_or("dup02.idx"),
    );
    dup_spec.identity = WireConnectorIdentity::External(String::from("EXT-DUP02"));
    dup_spec.lock_mode = HirFileLockMode::Manual;
    dup_spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    dup_spec.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: Some(HirAltKeySuppression::WhenAllByte(b'*')),
    }];
    let dsb = encode_file_connector_spec(&dup_spec);
    check_fileio_dup02_writes(&dsb);

    // SAFETY: Valid local slices/buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            dsb.as_ptr(),
            dsb.len(),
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
        let _ignored = coblang_rt_file_read(
            dsb.as_ptr(),
            dsb.len(),
            buf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_delete(
            dsb.as_ptr(),
            dsb.len(),
            buf.as_ptr(),
            8,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_close(dsb.as_ptr(), dsb.len(), 0, st.as_mut_ptr(), 0);
    }

    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises worker-thread `FILEIO_STATE` thread-local initialization and destructor teardown.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fileio_thread_local_teardown_runs_cleanly() {
    let _guard = lock_abi_test();
    let handle = std::thread::spawn(|| {
        close_all_open_connectors();
    });
    assert!(handle.join().is_ok());
}

/// Exercises `opt_code == 7` (`SortUsing`) on `coblang_rt_file_open` for a missing input file.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_using_missing_file_open_coverage() {
    let _guard = lock_abi_test();
    let missing_spec = base_spec(
        777,
        1,
        HirFileOrganization::Sequential,
        "/nonexistent/coblang_sort_using_missing.dat",
    );
    let ms_bytes = encode_file_connector_spec(&missing_spec);
    // SAFETY: `ms_bytes` is a valid serialized `FileConnectorWireSpec` buffer.
    unsafe {
        let rc_no_decl = coblang_rt_file_open(
            ms_bytes.as_ptr(),
            ms_bytes.len(),
            ptr::null(),
            0,
            0,
            7,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
        );
        assert_ne!(rc_no_decl, POST_IO_FATAL_ABORT);
        let rc_decl = coblang_rt_file_open(
            ms_bytes.as_ptr(),
            ms_bytes.len(),
            ptr::null(),
            0,
            0,
            7,
            1,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
        );
        assert_ne!(rc_decl, POST_IO_FATAL_ABORT);
    }
    close_all_open_connectors();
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

/// Exercises `-fcallfh` routing on `INDEXED` connectors across `OPEN`, `WRITE`, `START`, `READ`, `REWRITE`, `DELETE`, `UNLOCK`, and `CLOSE`.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_callfh_indexed_verbs(dir: &std::path::Path) {
    let idx_path = dir.join("cfh_idx.dat");
    let mut spec = base_spec(
        801,
        1,
        HirFileOrganization::Indexed,
        &idx_path.to_string_lossy(),
    );
    spec.access_mode = HirFileAccessMode::Dynamic;
    spec.assign = WireAssignKind::DynamicBuffer;
    spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    spec.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
    }];
    let sb = encode_file_connector_spec(&spec);
    let dyn_bytes = idx_path.to_string_lossy().into_owned().into_bytes();
    let mut st = *b"00";

    // SAFETY: All pointers/lengths reference valid stack/heap buffers in scope.
    unsafe {
        // Missing input open (`is_open == false`) + `dyn_opt == None` on `DynamicBuffer`.
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            0,
            1,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        // `CLOSE` on already-closed connector (`was_closed == true`, `disp_code == 4`, `COB_TRACE_IO` active).
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 4, st.as_mut_ptr(), 1);

        // `OPEN OUTPUT` (`opt_code == 1`) with `dyn_opt == Some`.
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            1,
            1,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        for rec in [b"K001ALT1", b"K002ALT2"] {
            let _ignored = coblang_rt_file_write(
                sb.as_ptr(),
                sb.len(),
                rec.as_ptr(),
                8,
                0,
                0,
                0,
                1,
                0,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 1);
        assert_eq!(&st, b"00");
    }
    exercise_callfh_indexed_start_and_read(&sb, &dyn_bytes);
}

/// Exercises `-fcallfh` `OPEN INPUT`/`OPEN I-O`, `START`, `READ`, `REWRITE`, `DELETE`, `UNLOCK`, and `DELETE FILE`.
///
/// # Arguments
///
/// * `sb` - Encoded `INDEXED` [`FileConnectorWireSpec`] bytes.
/// * `dyn_bytes` - Dynamic file path bytes.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_callfh_indexed_start_and_read(sb: &[u8], dyn_bytes: &[u8]) {
    let mut st = *b"00";
    // SAFETY: `sb` and `dyn_bytes` reference valid slices for the duration of this call.
    unsafe {
        // `OPEN INPUT` (`opt_code == 2`) + `CLOSE` then `OPEN I-O` (`mode == 2`).
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            0,
            2,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            2,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );

        let rbuf = [b' '; 8];
        let short_buf = [b' '; 2];
        // `START` across `start_kind` 0..=5, primary/alt/out-of-range `key_idx`, short & full `rec_slice`, and `None` `explicit_key`.
        for (sk, kidx, ek_opt, slice_ref) in [
            (0_i32, 0_i32, Some(&b"K001"[..]), &rbuf[..]),
            (1, 1, Some(&b"ALT1"[..]), &short_buf[..]),
            (2, 5, Some(&b"K001"[..]), &rbuf[..]),
            (3, 0, None, &rbuf[..]),
            (4, 0, Some(&b"K002"[..]), &rbuf[..]),
            (5, 0, None, &rbuf[..]),
        ] {
            let (kp, kl) = ek_opt.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
            let _ignored = coblang_rt_file_start(
                sb.as_ptr(),
                sb.len(),
                slice_ref.as_ptr(),
                slice_ref.len(),
                sk,
                kidx,
                kp,
                kl,
                0,
                1,
                st.as_mut_ptr(),
                0,
            );
        }
    }
    exercise_callfh_indexed_read_and_mutate(sb, dyn_bytes);
}

/// Exercises `-fcallfh` `READ` (`Next`/`Previous`/`Random`), `REWRITE`, `DELETE`, `UNLOCK`, `CLOSE`, and `DELETE FILE`.
///
/// # Arguments
///
/// * `sb` - Encoded `INDEXED` [`FileConnectorWireSpec`] bytes.
/// * `dyn_bytes` - Dynamic file path bytes.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_callfh_indexed_read_and_mutate(sb: &[u8], dyn_bytes: &[u8]) {
    let mut st = *b"00";
    let mut rbuf = [b' '; 8];
    // SAFETY: `sb`, `dyn_bytes`, `rbuf`, and `st` are valid buffers in scope.
    unsafe {
        // `READ` Next (`0`), Previous (`1`), Random (`2`) on primary (`0`), alt (`1`), out-of-range (`9`), None, and missing (`23`).
        let _ignored = coblang_rt_file_read(
            sb.as_ptr(),
            sb.len(),
            rbuf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(coblang_rt_file_last_rec_len(), 8);
        let _ignored = coblang_rt_file_read(
            sb.as_ptr(),
            sb.len(),
            rbuf.as_mut_ptr(),
            8,
            1,
            0,
            ptr::null(),
            0,
            0,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        for (kidx, ek_opt) in [
            (0_i32, Some(&b"K001"[..])),
            (1, Some(&b"ALT2"[..])),
            (9, Some(&b"K001"[..])),
            (0, None),
            (0, Some(&b"ZZZZ"[..])),
        ] {
            let (kp, kl) = ek_opt.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
            let _ignored = coblang_rt_file_read(
                sb.as_ptr(),
                sb.len(),
                rbuf.as_mut_ptr(),
                8,
                2,
                kidx,
                kp,
                kl,
                0,
                0,
                1,
                st.as_mut_ptr(),
                0,
            );
        }

        // `REWRITE`, `DELETE`, `UNLOCK`, `CLOSE`, and `DELETE FILE`.
        rbuf.copy_from_slice(b"K001ALT9");
        let _ignored = coblang_rt_file_rewrite(
            sb.as_ptr(),
            sb.len(),
            rbuf.as_ptr(),
            8,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_delete(
            sb.as_ptr(),
            sb.len(),
            b"K002ALT2".as_ptr(),
            8,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_unlock(sb.as_ptr(), sb.len(), st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_delete_physical(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            1,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Sets an in-process runtime environment variable via `DISPLAY UPON ENVIRONMENT-NAME`/`ENVIRONMENT-VALUE`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Environment variable value.
#[expect(unsafe_code, reason = "Stages UTF-8 slices into display env ABI.")]
fn set_rt_env_fio(key: &str, val: &str) {
    // SAFETY: `key` and `val` are valid UTF-8 byte slices.
    unsafe {
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(key.as_ptr(), key.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(val.as_ptr(), val.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
    }
}

/// Exercises `-fcallfh` routing across `RELATIVE` (`Sequential` & `Dynamic`), `SEQUENTIAL` advancing `WRITE`s,
/// and custom [`custom_keep_open_callfh`] callback registration.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn callfh_extfh_and_custom_callback_all_verbs_coverage() -> Result<()> {
    use coblang_rt::fileio_abi::test_support::set_callfh_to_extfh;

    let (dir, _guard) = fresh_dir("callfh-all")?;
    set_rt_env_fio("COB_TRACE_IO", "1");
    set_rt_env_fio("COB_TRACE_FILE", &dir.join("trace.log").to_string_lossy());
    set_callfh_to_extfh(true);
    exercise_callfh_indexed_verbs(&dir);

    let seq_path = dir.join("cfh_seq.dat");
    let mut seq_spec = base_spec(
        802,
        1,
        HirFileOrganization::Sequential,
        &seq_path.to_string_lossy(),
    );
    seq_spec.assign = WireAssignKind::ExternalEnv(String::from("CFHSEQ"));
    set_rt_env_fio("DD_CFHSEQ", &seq_path.to_string_lossy());
    let ssb = encode_file_connector_spec(&seq_spec);
    let mut st = *b"00";

    // SAFETY: `ssb` and `st` remain valid throughout.
    unsafe {
        // Sequential advancing `WRITE`s (`adv_kind` 0..=4) + failed write when closed.
        let _ignored = coblang_rt_file_write(
            ssb.as_ptr(),
            ssb.len(),
            b"CLOSEDWR".as_ptr(),
            8,
            0,
            0,
            0,
            1,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            ssb.as_ptr(),
            ssb.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        for adv in 0..=4 {
            let _ignored = coblang_rt_file_write(
                ssb.as_ptr(),
                ssb.len(),
                b"ADVLINE1".as_ptr(),
                8,
                adv,
                1,
                0,
                1,
                0,
                st.as_mut_ptr(),
                0,
            );
        }
        let _ignored = coblang_rt_file_close(ssb.as_ptr(), ssb.len(), 0, st.as_mut_ptr(), 1);
    }

    exercise_callfh_relative_and_custom_cb(&dir);
    set_rt_env_fio("COB_TRACE_IO", "0");
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `-fcallfh` `RELATIVE` (`Sequential` & `Dynamic`) verbs and [`custom_keep_open_callfh`].
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_callfh_relative_and_custom_cb(dir: &std::path::Path) {
    let rel_path = dir.join("cfh_rel.dat");
    let rel_seq_spec = base_spec(
        803,
        1,
        HirFileOrganization::Relative,
        &rel_path.to_string_lossy(),
    );
    let rsb_seq = encode_file_connector_spec(&rel_seq_spec);
    let mut rel_dyn_spec = rel_seq_spec;
    rel_dyn_spec.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 803,
        owner_fc: 2,
    };
    rel_dyn_spec.access_mode = HirFileAccessMode::Dynamic;
    let rsb_dyn = encode_file_connector_spec(&rel_dyn_spec);
    let mut st = *b"00";

    // SAFETY: `rsb_seq`, `rsb_dyn`, and `st` are valid buffers in scope.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb_seq.as_ptr(),
            rsb_seq.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            rsb_seq.as_ptr(),
            rsb_seq.len(),
            b"RELREC01".as_ptr(),
            8,
            0,
            0,
            0,
            1,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(coblang_rt_file_last_rel_key(), 1);
        let _ignored =
            coblang_rt_file_close(rsb_seq.as_ptr(), rsb_seq.len(), 0, st.as_mut_ptr(), 1);
    }
    exercise_callfh_rel_dyn_and_custom_cb(&rsb_dyn);
}

/// Exercises `-fcallfh` dynamic `RELATIVE` `WRITE`/`START`/`READ` and [`custom_keep_open_callfh`] `CLOSE`/`OPEN`.
///
/// # Arguments
///
/// * `rsb_dyn` - Encoded dynamic `RELATIVE` [`FileConnectorWireSpec`] bytes.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_callfh_rel_dyn_and_custom_cb(rsb_dyn: &[u8]) {
    use coblang_rt::{coblang_rt_register_callfh, fileio_abi::test_support::set_callfh_to_extfh};

    let mut st = *b"00";
    // SAFETY: `rsb_dyn` and `st` are valid buffers in scope.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb_dyn.as_ptr(),
            rsb_dyn.len(),
            ptr::null(),
            0,
            2,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            rsb_dyn.as_ptr(),
            rsb_dyn.len(),
            b"RELREC02".as_ptr(),
            8,
            0,
            0,
            2,
            1,
            0,
            st.as_mut_ptr(),
            0,
        );
        let mut rbuf = [0_u8; 8];
        for rk in [99_i64, 1] {
            let _ignored = coblang_rt_file_start(
                rsb_dyn.as_ptr(),
                rsb_dyn.len(),
                rbuf.as_ptr(),
                8,
                0,
                0,
                ptr::null(),
                0,
                rk,
                1,
                st.as_mut_ptr(),
                0,
            );
        }
        for rk_mode in [0_i32, 2] {
            let _ignored = coblang_rt_file_read(
                rsb_dyn.as_ptr(),
                rsb_dyn.len(),
                rbuf.as_mut_ptr(),
                8,
                rk_mode,
                0,
                ptr::null(),
                0,
                1,
                0,
                1,
                st.as_mut_ptr(),
                0,
            );
        }
        coblang_rt_register_callfh(Some(custom_keep_open_callfh));
        let _ignored =
            coblang_rt_file_close(rsb_dyn.as_ptr(), rsb_dyn.len(), 0, st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_open(
            rsb_dyn.as_ptr(),
            rsb_dyn.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        set_callfh_to_extfh(true);
        let _ignored =
            coblang_rt_file_close(rsb_dyn.as_ptr(), rsb_dyn.len(), 0, st.as_mut_ptr(), 1);
    }
    set_callfh_to_extfh(false);
    // SAFETY: `rsb_dyn` and `st` are valid stack buffers; exercises `CLOSE` trace when `pm.is_none() && callfh.is_none()`.
    unsafe {
        let _ignored =
            coblang_rt_file_close(rsb_dyn.as_ptr(), rsb_dyn.len(), 0, st.as_mut_ptr(), 1);
    }
}

/// Covers Phase 7 `coblang_rt_sort_pump_using_connector`, `coblang_rt_sort_drain_giving_connector`,
/// `peek_wire_registry_key` malformed inputs, and `coblang_rt_m13_set_stmt_loc` fast-path states.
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
    reason = "Direct C-ABI test harness calls for Phase 7 bulk sort/fileio entrypoints."
)]
fn phase7_bulk_sort_io_registry_and_stmt_loc_abi_coverage() -> Result<()> {
    let (dir, _g) = fresh_dir("phase7-bulk")?;
    reset_all_sort_sessions();
    close_all_open_connectors();
    set_suppress_fatal_exit_for_tests(true);
    coblang_rt::m13_abi::reset_m13_state();

    // 1. coblang_rt_m13_set_stmt_loc: unarmed empty -> armed -> loc_len==0 && stmt_len>0 -> armed empty clear!
    // SAFETY: Null pointers with zero lengths and valid static byte slices satisfy preconditions.
    unsafe {
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(ptr::null(), 0, ptr::null(), 0),
            0
        );
        let loc_bytes = b"MAIN; P1; 12\tprog.cob";
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(
                loc_bytes.as_ptr(),
                loc_bytes.len(),
                b"READ".as_ptr(),
                4
            ),
            0
        );
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(ptr::null(), 0, b"WRITE".as_ptr(), 5),
            0
        );
        assert_eq!(
            coblang_rt::coblang_rt_m13_set_stmt_loc(ptr::null(), 0, ptr::null(), 0),
            0
        );
    }

    // 2. Malformed wire specs for `peek_wire_registry_key` + `UnitOwned::to_diag_string` + `mark_tx_connector_dirty`.
    exercise_phase7_wire_keys_and_tx_dirty(&dir);

    // 3. Bulk pump & drain pointer guards, empty stack, `sort_return_val != 0`, and full lifecycle matrix.
    exercise_phase7_bulk_pump_and_drain_guards(&dir);
    exercise_phase7_bulk_pump_and_drain_lifecycles(&dir)?;

    set_suppress_fatal_exit_for_tests(false);
    reset_all_sort_sessions();
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `peek_wire_registry_key` malformed tags/lengths, `UnitOwned::to_diag_string`, and `mark_tx_connector_dirty`.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_wire_keys_and_tx_dirty(dir: &std::path::Path) {
    use coblang_rt::fileio_abi::test_support::exercise_internal_fallbacks;

    let mut st = *b"00";
    for bad_wire in [
        &b"BAD"[..],
        &b"CBFC"[..],
        &b"CBFC\x00\x01"[..],
        &b"CBFC\x00\x01\x02\x03\x04\x05"[..],
        &b"CBFC\x00\x99\x00\x00\x00\x99\x00\x00\x00TRUNC"[..],
        &b"CBFC\x01\x01"[..],
        &b"CBFC\x01\x04\x00AB"[..],
        &b"CBFC\x01\x01\x00\xFF"[..],
        &b"CBFC\x09"[..],
    ] {
        // SAFETY: `bad_wire` and `st` are valid stack slices.
        unsafe {
            assert_eq!(
                coblang_rt_file_close(bad_wire.as_ptr(), bad_wire.len(), 0, st.as_mut_ptr(), 0),
                POST_IO_FATAL_ABORT
            );
        }
    }

    // Exercises `parsed_key = UnitOwned { 77777, 88888 }` + `ConnectorRegistryKey::UnitOwned::to_diag_string()` and `Named` fallback!
    exercise_internal_fallbacks("U:77777:88888");
    exercise_internal_fallbacks("U:77777:bad");
    exercise_internal_fallbacks("U:bad:bad");

    // Two distinct connector names sharing one path in `Extend` mode to hit `cp.dirty_file_name != Some(...)` in `mark_tx_connector_dirty`.
    let shared_tx = dir.join("shared_tx.txt");
    let mut sp_a = base_spec(
        910,
        1,
        HirFileOrganization::LineSequential,
        &shared_tx.to_string_lossy(),
    );
    sp_a.file_name = String::from("FTX-A");
    sp_a.sharing_mode = Some(coblang_hir::HirFileSharingMode::AllOther);
    let mut sp_b = base_spec(
        910,
        2,
        HirFileOrganization::LineSequential,
        &shared_tx.to_string_lossy(),
    );
    sp_b.file_name = String::from("FTX-B");
    sp_b.sharing_mode = Some(coblang_hir::HirFileSharingMode::AllOther);
    let wb_a = encode_file_connector_spec(&sp_a);
    let wb_b = encode_file_connector_spec(&sp_b);
    // SAFETY: `wb_a`, `wb_b`, and `st` are valid buffers; keep both open simultaneously so `cp.dirty` stays true!
    unsafe {
        let _ignored = coblang_rt_file_open(
            wb_a.as_ptr(),
            wb_a.len(),
            ptr::null(),
            0,
            3,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            wb_b.as_ptr(),
            wb_b.len(),
            ptr::null(),
            0,
            3,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            wb_a.as_ptr(),
            wb_a.len(),
            b"TXLINE01".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            wb_b.as_ptr(),
            wb_b.len(),
            b"TXLINE02".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(wb_a.as_ptr(), wb_a.len(), 0, st.as_mut_ptr(), 0);
        let _ignored = coblang_rt_file_close(wb_b.as_ptr(), wb_b.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Exercises null/zero pointer guards and empty-session guards on `coblang_rt_sort_drain_giving_connector`.
///
/// # Arguments
///
/// * `sp` - Encoded `FileConnectorWireSpec` bytes.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Direct C-ABI test harness calls testing null/invalid pointer guards."
)]
fn exercise_phase7_drain_pointer_guards(sp: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Validated stack buffers and explicit null-pointer guard combinations.
    unsafe {
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                0,
                0,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                ptr::null_mut(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                ptr::null(),
                4,
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
    }
}

/// Exercises `sort_return != 0` early-abort guards on Phase 7 pump and drain C-ABI functions.
///
/// # Arguments
///
/// * `sp` - Encoded connector wire spec.
/// * `empty_keys_plan` - Encoded empty-keys sort plan.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_sort_return_abort_guards(sp: &[u8], empty_keys_plan: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Validated stack buffers for `sort_return != 0` abort tests.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(empty_keys_plan.as_ptr(), empty_keys_plan.len(), 8, 8, 0),
            0
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp.as_ptr(),
                sp.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                16
            ),
            16
        );
        assert_eq!(coblang_rt_sort_end(), 16);

        assert_eq!(
            coblang_rt_sort_begin(empty_keys_plan.as_ptr(), empty_keys_plan.len(), 8, 8, 0),
            0
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                16
            ),
            16
        );
        assert_eq!(coblang_rt_sort_end(), 16);
    }
}

/// Exercises null/zero pointer guards, empty-session guards, `sort_return != 0`, and invalid plan specs on Phase 7 sort ABI functions.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Direct C-ABI test harness calls testing null/invalid pointer guards."
)]
fn exercise_phase7_bulk_pump_and_drain_guards(dir: &std::path::Path) {
    let dummy_path = dir.join("guard.txt");
    let sp = encode_file_connector_spec(&base_spec(
        911,
        1,
        HirFileOrganization::LineSequential,
        &dummy_path.to_string_lossy(),
    ));
    let mut st = *b"00";

    let empty_keys_plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: Vec::new(),
    });
    let zero_key_plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: vec![RuntimeTableSortKey {
            direction: HirSortDirection::Ascending,
            rel_offset: 0,
            byte_len: 0,
            spec: RuntimeFieldSpec {
                desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                    byte_len: 1,
                    justified: JustifiedSpec::Left,
                }),
                packed_sign_rule: PackedSignPolicy::Gnu,
            },
        }],
    });

    // SAFETY: Validated stack buffers and explicit null-pointer guard combinations.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(zero_key_plan.as_ptr(), zero_key_plan.len(), 8, 8, 0),
            16
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                8,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                ptr::null(),
                4,
                ptr::null_mut(),
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
    }
    exercise_phase7_drain_pointer_guards(&sp);
    exercise_phase7_sort_return_abort_guards(&sp, &empty_keys_plan);
}

/// Exercises draining while `SortSession` is still in `AcceptingInput` phase (`return 16`).
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_out_fix` - Fixed output wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_premature_drain_before_finish(plan: &[u8], sp_out_fix: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(
                plan.as_ptr(),
                plan.len(),
                2,
                8,
                SORT_FLAG_DUPLICATES_IN_ORDER
            ),
            0
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_out_fix.as_ptr(),
                sp_out_fix.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(coblang_rt_sort_end(), 16);
    }
}

/// Exercises corrupt wire specs and unopened connectors during bulk `SORT` pump and drain phases.
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_in` - Input wire spec.
/// * `sp_out_fix` - Fixed output wire spec.
/// * `sp_unopen` - Unopened connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_corrupt_and_unopened_pump_drain(
    plan: &[u8],
    sp_in: &[u8],
    sp_out_fix: &[u8],
    sp_unopen: &[u8],
) {
    exercise_phase7_premature_drain_before_finish(plan, sp_out_fix);
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: All slices and stack buffers remain valid throughout these synchronous C-ABI calls.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(
                plan.as_ptr(),
                plan.len(),
                2,
                8,
                SORT_FLAG_DUPLICATES_IN_ORDER
            ),
            0
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                b"BAD".as_ptr(),
                3,
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            -1
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        assert_eq!(&st, b"47");
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                fd.as_mut_ptr(),
                8,
                ptr::null_mut(),
                0
            ),
            -1
        );

        let _ignored = coblang_rt_file_open(
            sp_in.as_ptr(),
            sp_in.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_in.as_ptr(),
                sp_in.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored = coblang_rt_file_close(sp_in.as_ptr(), sp_in.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
    }
    exercise_phase7_corrupt_and_unopened_drain(sp_unopen);
}

/// Exercises corrupt wire spec (`-1`) and unopened connector (`"48"`) paths on `coblang_rt_sort_drain_giving_connector`.
///
/// # Arguments
///
/// * `sp_unopen` - Unopened connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_corrupt_and_unopened_drain(sp_unopen: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                b"BAD".as_ptr(),
                3,
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            -1
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                2,
                8,
                1,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        assert_eq!(&st, b"48");
        assert_eq!(coblang_rt_sort_end(), 0);
    }
}

/// Exercises full `SORT` + `MERGE` bulk pump/drain lifecycles, `-fcallfh`, unlinked metadata fallback, and error/abort paths.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `exercise_phase7_clean_merge_callfh_and_varying` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_phase7_bulk_pump_and_drain_lifecycles(dir: &std::path::Path) -> Result<()> {
    use coblang_rt::fileio_abi::test_support::set_callfh_to_extfh;

    let plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: Vec::new(),
    });
    let in_p = dir.join("bulk_in.txt");
    let out_fix_p = dir.join("bulk_out_fix.txt");
    let out_var_p = dir.join("bulk_out_var.txt");
    fs::write(&in_p, b"CC000003\nAA000001\nBB000002\n")?;

    let sp_in = encode_file_connector_spec(&base_spec(
        912,
        1,
        HirFileOrganization::LineSequential,
        &in_p.to_string_lossy(),
    ));
    let sp_out_fix = encode_file_connector_spec(&base_spec(
        912,
        2,
        HirFileOrganization::LineSequential,
        &out_fix_p.to_string_lossy(),
    ));
    let mut var_wire = base_spec(
        912,
        3,
        HirFileOrganization::LineSequential,
        &out_var_p.to_string_lossy(),
    );
    var_wire.record_format = HirRecordFormat::Varying;
    var_wire.min_record_bytes = 2;
    let sp_out_var = encode_file_connector_spec(&var_wire);
    let sp_unopen = encode_file_connector_spec(&base_spec(
        912,
        4,
        HirFileOrganization::LineSequential,
        &dir.join("unopen.txt").to_string_lossy(),
    ));

    exercise_phase7_corrupt_and_unopened_pump_drain(&plan, &sp_in, &sp_out_fix, &sp_unopen);
    exercise_phase7_clean_merge_callfh_and_varying(
        dir,
        &plan,
        &in_p,
        &sp_in,
        &sp_out_fix,
        &sp_out_var,
        &sp_unopen,
    )?;
    set_callfh_to_extfh(false);
    assert_eq!(
        fs::read_to_string(&out_fix_p)?,
        "AA000001\nBB000002\nCC000003\n"
    );
    Ok(())
}

/// Exercises Fixed `GIVING` drain and post-finish `pump` rejection (`return 16`).
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_in` - Input wire spec.
/// * `sp_out_fix` - Fixed output wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_fixed_sort_and_late_pump(plan: &[u8], sp_in: &[u8], sp_out_fix: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 2, 8, 0), 0);
        let _ignored = coblang_rt_file_open(
            sp_in.as_ptr(),
            sp_in.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_in.as_ptr(),
                sp_in.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored = coblang_rt_file_close(sp_in.as_ptr(), sp_in.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        let _ignored = coblang_rt_file_open(
            sp_in.as_ptr(),
            sp_in.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            sp_out_fix.as_ptr(),
            sp_out_fix.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_out_fix.as_ptr(),
                sp_out_fix.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_out_fix.as_ptr(), sp_out_fix.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_in.as_ptr(),
                sp_in.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        let _ignored = coblang_rt_file_close(sp_in.as_ptr(), sp_in.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_end(), 16);
    }
}

/// Exercises `-fcallfh` `MERGE` input pump and Varying `GIVING` drain.
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_out_fix` - Existing sorted file wire spec used as `MERGE` input.
/// * `sp_out_var` - Varying output wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_callfh_merge_and_varying_drain(
    plan: &[u8],
    sp_out_fix: &[u8],
    sp_out_var: &[u8],
) {
    use coblang_rt::fileio_abi::test_support::set_callfh_to_extfh;

    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        set_callfh_to_extfh(true);
        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 2, 8, SORT_FLAG_IS_MERGE),
            0
        );
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 0);
        let _ignored = coblang_rt_file_open(
            sp_out_fix.as_ptr(),
            sp_out_fix.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_out_fix.as_ptr(),
                sp_out_fix.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_out_fix.as_ptr(), sp_out_fix.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        let _ignored = coblang_rt_file_open(
            sp_out_var.as_ptr(),
            sp_out_var.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_out_var.as_ptr(),
                sp_out_var.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                2,
                8,
                1,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_out_var.as_ptr(), sp_out_var.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_end(), 0);
    }
}

/// Exercises unlinked-file `fs::metadata` fallback, `MERGE` pump, and `-fcallfh` Varying `GIVING` drain.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `plan` - Encoded sort plan.
/// * `in_p` - Input file path.
/// * `sp_in` - Input wire spec.
/// * `sp_out_fix` - Fixed output wire spec.
/// * `sp_out_var` - Varying output wire spec.
/// * `sp_unopen` - Unopened connector wire spec.
///
/// # Errors
///
/// Propagates scratch file I/O errors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_clean_merge_callfh_and_varying(
    dir: &std::path::Path,
    plan: &[u8],
    in_p: &std::path::Path,
    sp_in: &[u8],
    sp_out_fix: &[u8],
    sp_out_var: &[u8],
    sp_unopen: &[u8],
) -> Result<()> {
    exercise_phase7_fixed_sort_and_late_pump(plan, sp_in, sp_out_fix);
    _ = in_p;
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    let unlinked_p = dir.join("unlinked_in.txt");
    fs::write(&unlinked_p, b"BB000002\nAA000001\n")?;
    let sp_unlink = encode_file_connector_spec(&base_spec(
        913,
        1,
        HirFileOrganization::LineSequential,
        &unlinked_p.to_string_lossy(),
    ));

    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 2, 8, 0), 0);
        let _ignored = coblang_rt_file_open(
            sp_unlink.as_ptr(),
            sp_unlink.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        fs::remove_file(&unlinked_p)?;
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp_unlink.as_ptr(),
                sp_unlink.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                0
            ),
            0
        );
        let _ignored =
            coblang_rt_file_close(sp_unlink.as_ptr(), sp_unlink.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_unopen.as_ptr(),
                sp_unopen.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                2,
                8,
                1,
                ptr::null_mut(),
                0
            ),
            -1
        );
        assert_eq!(coblang_rt_sort_end(), 0);
    }

    exercise_phase7_shared_rollback_extend(dir)?;
    exercise_phase7_callfh_merge_and_varying_drain(plan, sp_out_fix, sp_out_var);
    Ok(())
}

/// Exercises two distinct rollback-enabled connectors extending the same backing file path.
///
/// # Arguments
///
/// * `dir` - Temporary test directory.
///
/// # Errors
///
/// Propagates scratch file I/O errors.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn exercise_phase7_shared_rollback_extend(dir: &std::path::Path) -> Result<()> {
    let mut st = *b"00";
    let shared_tx_p = dir.join("shared_tx_ext.txt");
    fs::write(&shared_tx_p, b"INIT0000\n")?;
    let spec_first = encode_file_connector_spec(&base_spec(
        914,
        1,
        HirFileOrganization::LineSequential,
        &shared_tx_p.to_string_lossy(),
    ));
    let spec_second = encode_file_connector_spec(&base_spec(
        914,
        2,
        HirFileOrganization::LineSequential,
        &shared_tx_p.to_string_lossy(),
    ));
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        for sb_cur in [&spec_first, &spec_second, &spec_second] {
            let _ignored = coblang_rt_file_open(
                sb_cur.as_ptr(),
                sb_cur.len(),
                ptr::null(),
                0,
                3,
                0,
                1,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            let _ignored = coblang_rt_file_write(
                sb_cur.as_ptr(),
                sb_cur.len(),
                b"REC00001".as_ptr(),
                8,
                0,
                0,
                0,
                1,
                0,
                st.as_mut_ptr(),
                0,
            );
            let _ignored =
                coblang_rt_file_close(sb_cur.as_ptr(), sb_cur.len(), 0, st.as_mut_ptr(), 0);
        }
    }
    Ok(())
}

/// Verifies parameterized `linux_fcntl_setlk_cmd` for both 32-bit `ILP32` (`F_SETLK64 = 13`) and 64-bit `LP64` (`F_SETLK = 6`).
///
/// # Panics
///
/// Panics if `linux_fcntl_setlk_cmd` does not return the expected `fcntl` command integer.
#[test]
fn linux_fcntl_setlk_cmd_covers_32bit_and_64bit() {
    assert_eq!(
        coblang_rt::fileio_abi::linux_fcntl_setlk_cmd(coblang_common::PointerByteWidth::Bytes4),
        13
    );
    assert_eq!(
        coblang_rt::fileio_abi::linux_fcntl_setlk_cmd(coblang_common::PointerByteWidth::Bytes8),
        6
    );
}
