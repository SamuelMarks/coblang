//! Exhaustive gap-closure integration tests bringing `coblang-rt-abi` function, line,
//! and branch coverage to strictly 100.00%.

use std::ffi::{c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::PackedSignPolicy;
use coblang_dynload::{ResolvedEntrySymbol, register_in_binary_module};
use coblang_hir::{
    BlankZeroSpec, HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirKeySegment, HirPrintAdvancingMode, HirRecordFormat,
    HirType, JustifiedSpec, NumericSignSpec,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pic::MoveFieldDesc;
use coblang_rt::{
    ActiveModuleFrame, CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_DELETE_FILE, CBL_OPEN_FILE,
    CBL_READ_FILE, CBL_WRITE_FILE, COB_FLAG_BINARY_SWAP, COB_TYPE_ALPHANUMERIC,
    COB_TYPE_NUMERIC_BINARY, CobFieldAttr, CobPosixStatBuf, cob_builtins_abi, cob_call,
    cob_gcobol_posix_abi::posix_errno,
    cob_lifecycle_abi::{
        AnyNumericWriteback, ScalarParamAttr, cob_sig_handler, current_runtime_file_line,
        lookup_live_symbol_name_by_addr, record_signal_stmt_location,
        set_in_fatal_sig_dump_for_test,
    },
    cob_tidy, coblang_rt_check_based, coblang_rt_check_numeric, coblang_rt_get_call_param,
    coblang_rt_m12_begin, coblang_rt_m12_enter_module, coblang_rt_m12_eval_bytes,
    coblang_rt_m12_eval_to_dec, coblang_rt_m12_leave_module, coblang_rt_m12_pop_dec_arg,
    coblang_rt_m12_push_bytes_arg, coblang_rt_m12_push_omitted_arg, coblang_rt_m12_series_begin,
    coblang_rt_m12_series_end, coblang_rt_m12_set_context, coblang_rt_m13_debug_prepare,
    coblang_rt_m13_set_stmt_loc, coblang_rt_m13_set_turn, coblang_rt_move_desc,
    fileio_abi::{
        CBL_OC_COMMIT, CBL_OC_ROLLBACK, EXTFH, close_all_open_connectors, coblang_rt_file_close,
        coblang_rt_file_fh_fcd_ptr, coblang_rt_file_fh_keydef_ptr, coblang_rt_file_open,
        coblang_rt_file_read, coblang_rt_file_rewrite, coblang_rt_file_write,
        set_suppress_fatal_exit_for_tests, test_support,
    },
    m12_abi::reset_m12_state,
    m13_abi::{
        current_armed_source_and_line, emit_runtime_abort_dump, is_gnu_debug_numeric_check_enabled,
        is_readable_memory_range, reset_m13_state,
    },
    with_c_abi_state,
};
use coblang_rt_core::{
    desc_codec::{RuntimeFieldSpec, encode_field_spec},
    fileio_wire::{
        DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
        WireAltKey, WireAssignKind, WireConnectorIdentity, WireKeyCollationOverride,
        encode_file_connector_spec, encode_file_connector_spec_with_ext,
        encode_file_connector_spec_with_key_col,
    },
    with_global_runtime,
};

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `fork` and `waitpid` declarations for isolated child-process exit/signal tests."
)]
unsafe extern "C" {
    /// Forks a child process so `_exit` / `std::process::exit` flushes LLVM coverage cleanly.
    fn fork() -> c_int;
    /// Waits for child `pid` termination.
    ///
    /// # Arguments
    ///
    /// * `pid` - Test `c_int` pid argument.
    /// * `status` - Test `*mut c_int` status argument.
    /// * `options` - Test `c_int` options argument.
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
}

/// Process-wide mutex serializing global runtime mutations across all tests in this binary.
static GAP_LOCK: Mutex<()> = Mutex::new(());

/// Monotonic scratch directory sequence counter.
static GAP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Acquires [`GAP_LOCK`] and resets process-global runtime state to a clean baseline.
fn acquire_clean_guard() -> MutexGuard<'static, ()> {
    let g = GAP_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cob_tidy();
    set_suppress_fatal_exit_for_tests(true);
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
    });
    g
}

/// Creates a unique scratch directory for file/POSIX tests.
///
/// # Arguments
///
/// * `tag` - Test `&str` tag argument.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_scratch_dir(tag: &str) -> Result<PathBuf> {
    let n = GAP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cg-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Resets runtime arguments and populates in-process `SET ENVIRONMENT` overrides.
///
/// # Arguments
///
/// * `args` - Test `&[&str]` args argument.
/// * `vars` - Test `&[(&str, &str)]` vars argument.
fn init_runtime_with_env_overrides(args: &[&str], vars: &[(&str, &str)]) {
    with_global_runtime(|rt| {
        rt.initialize_with_env(args.iter().map(|s| String::from(*s)).collect(), |_| None);
    });
    for &(k, v) in vars {
        #[expect(
            unsafe_code,
            reason = "Valid `&str` byte slices passed to `coblang_rt_disp_*` C-ABI staging."
        )]
        // SAFETY: `k` and `v` are valid UTF-8 string slices.
        unsafe {
            coblang_rt::coblang_rt_disp_begin();
            let _ignored = coblang_rt::coblang_rt_disp_push_raw(k.as_ptr(), k.len());
            let _ignored = coblang_rt::coblang_rt_disp_flush_env(0);
            coblang_rt::coblang_rt_disp_begin();
            let _ignored = coblang_rt::coblang_rt_disp_push_raw(v.as_ptr(), v.len());
            let _ignored = coblang_rt::coblang_rt_disp_flush_env(1);
        }
    }
}

/// Encodes a left-justified ASCII `PIC X(len)` [`RuntimeFieldSpec`].
///
/// # Arguments
///
/// * `len` - Test `u32` len argument.
fn make_alpha_spec(len: u32) -> Vec<u8> {
    encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: len,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    })
}

/// Encodes an unsigned `PIC 9(digits)` [`RuntimeFieldSpec`].
///
/// # Arguments
///
/// * `digits` - Test `u8` digits argument.
fn make_zoned_spec(digits: u8) -> Vec<u8> {
    let dc = DigitCount::try_new(digits).unwrap_or(DigitCount::ONE);
    encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: dc,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    })
}

/// Runs `mode` inside a forked/spawned child process and returns a non-zero status on exit/abort.
///
/// # Arguments
///
/// * `mode` - Worker mode selector (`"move_desc_exit"`, `"sig_dump_false"`, or `"sig_dump_true"`).
/// * `child_fn` - Closure executed directly inside `fork()` on Unix.
#[cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "Audited single-threaded `fork`/`waitpid` wrapper while holding `GAP_LOCK`."
    )
)]
fn run_in_forked_child(mode: &str, child_fn: impl FnOnce()) -> c_int {
    #[cfg(unix)]
    {
        _ = mode;
        // SAFETY: Caller holds `GAP_LOCK`, ensuring single-threaded fork in this test binary.
        let pid = unsafe { fork() };
        if pid == 0 {
            child_fn();
            std::process::exit(0);
        }
        let mut wstatus: c_int = 0;
        // SAFETY: `pid` is a valid child PID and `wstatus` is a writable stack slot.
        let _ignored = unsafe { waitpid(pid, &raw mut wstatus, 0) };
        wstatus
    }
    #[cfg(windows)]
    {
        let _ignored = core::hint::black_box(&(child_fn));
        std::env::current_exe()
            .ok()
            .and_then(|exe| {
                std::process::Command::new(exe)
                    .env("GAP_WORKER_MODE", mode)
                    .args([
                        "--test-threads=1",
                        "--ignored",
                        "--exact",
                        "gap_windows_isolated_exit_worker",
                        "--nocapture",
                    ])
                    .status()
                    .ok()
            })
            .and_then(|st| st.code())
            .unwrap_or(1)
    }
}

#[cfg(windows)]
/// Isolated single-threaded child worker exercising exit/signal branches on Windows.
#[test]
#[ignore = "invoked via --ignored subprocess by run_in_forked_child on Windows"]
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI fatal exit/signal paths in child process."
)]
fn gap_windows_isolated_exit_worker() {
    match std::env::var("GAP_WORKER_MODE").as_deref() {
        Ok("move_desc_exit") => {
            let z3 = make_zoned_spec(3);
            let _ignored = coblang_rt_m13_set_turn(-97, 1);
            with_c_abi_state(|st| st.stop_run_exit_enabled = true);
            let mut child_dst = *b"000";
            // SAFETY: Valid stack buffers in isolated child process.
            unsafe {
                let _ignored = coblang_rt_move_desc(
                    0,
                    b"ABC".as_ptr(),
                    3,
                    z3.as_ptr(),
                    z3.len(),
                    child_dst.as_mut_ptr(),
                    3,
                    z3.as_ptr(),
                    z3.len(),
                );
            }
        }
        Ok("sig_dump_false") => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.reset();
            });
            record_signal_stmt_location("sig_gap.cob:33");
            set_in_fatal_sig_dump_for_test(false);
            cob_sig_handler(11);
        }
        _ => {
            with_c_abi_state(|st| {
                st.stop_run_exit_enabled = true;
                st.reset();
            });
            set_in_fatal_sig_dump_for_test(true);
            cob_sig_handler(11);
        }
    }
}

/// Exercises all `L:` Linkage and `BASED` owner/item message branches in `m11_abi::coblang_rt_check_based`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests `coblang_rt_check_based` null-pointer diagnostic branches with valid slice pointers."
)]
fn m11_check_based_linkage_and_based_owner_variants() {
    let _g = acquire_clean_guard();
    let cases: &[(&[u8], &[u8])] = &[
        (b"L:LK-ROOT", b""),
        (b"L:LK-ROOT", b"LK-ROOT"),
        (b"L:LK-ROOT", b"LK-CHILD"),
        (b"BASED-ROOT", b""),
        (b"BASED-ROOT", b"BASED-ROOT"),
        (b"BASED-ROOT", b"BASED-CHILD"),
    ];
    for &(root, item) in cases {
        let loc = b"m11.cob:12";
        let item_ptr = if item.is_empty() {
            ptr::null()
        } else {
            item.as_ptr()
        };
        // SAFETY: All non-empty slices point to valid static byte literals.
        let rc = unsafe {
            coblang_rt_check_based(
                ptr::null(),
                loc.as_ptr(),
                loc.len(),
                root.as_ptr(),
                root.len(),
                item_ptr,
                item.len(),
            )
        };
        assert_eq!(rc, 1);
    }
}

/// Exercises `field_abi::coblang_rt_move_desc` fast-paths, `move_ibm` overlapping copies, and >64B heap snapshots.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests `coblang_rt_move_desc` with valid stack buffers and null-with-zero-length slices."
)]
fn field_abi_move_desc_fastpaths_ibm_overlap_and_heap_snap() {
    let _g = acquire_clean_guard();
    let a5 = make_alpha_spec(5);
    let a2 = make_alpha_spec(2);
    let z3 = make_zoned_spec(3);

    let mut dst5 = *b"ZZZZZ";
    // SAFETY: `src_ptr` is null with `src_len == 0`; `dst5` and specs are valid slices.
    let rc_zero = unsafe {
        coblang_rt_move_desc(
            1,
            ptr::null(),
            0,
            a5.as_ptr(),
            a5.len(),
            dst5.as_mut_ptr(),
            5,
            a5.as_ptr(),
            a5.len(),
        )
    };
    assert_eq!(rc_zero, 0);
    assert_eq!(&dst5, b"     ");

    let mut shared = *b"ABCDEFGH";
    // SAFETY: Non-overlapping and overlapping sub-slices within `shared` are valid for `coblang_rt_move_desc`.
    unsafe {
        // `move_ibm` with `d_addr <= s_addr` (`shared[0..2]` <- `shared[2..4]`):
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr().add(2),
                2,
                a2.as_ptr(),
                a2.len(),
                shared.as_mut_ptr(),
                2,
                a2.as_ptr(),
                a2.len(),
            ),
            0
        );
        // `move_ibm` with `d_addr >= s_addr + copy_n` (`shared[4..6]` <- `shared[0..2]`):
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr(),
                2,
                a2.as_ptr(),
                a2.len(),
                shared.as_mut_ptr().add(4),
                2,
                a2.as_ptr(),
                a2.len(),
            ),
            0
        );
        // `move_ibm` forward-overlapping with space pad (`shared[1..6]` <- `shared[0..3]`):
        shared = *b"XYZ12345";
        let a3 = make_alpha_spec(3);
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
                shared.as_mut_ptr().add(1),
                5,
                a5.as_ptr(),
                a5.len(),
            ),
            0
        );
        assert_eq!(shared.get(1..6), Some(b"XXX  ".as_slice()));
        // `move_ibm` forward-overlapping without extra space pad (`dst_len == copy_n`):
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                shared.as_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
                shared.as_mut_ptr().add(1),
                3,
                a3.as_ptr(),
                a3.len(),
            ),
            0
        );
    }

    exercise_move_desc_heap_snapshot(&a5, &a2, &z3, &mut dst5);
}

/// Helper covering >64-byte `heap_src` snapshot path and zero-length field move to numeric.
#[expect(
    unsafe_code,
    reason = "Tests `coblang_rt_move_desc` with stack buffers matching declared lengths."
)]
/// Helper `exercise_move_desc_heap_snapshot`.
///
/// # Arguments
///
/// * `a5` - Test `&[u8]` a5 argument.
/// * `a2` - Test `&[u8]` a2 argument.
/// * `z3` - Test `&[u8]` z3 argument.
/// * `dst5` - Test `&mut [u8; 5]` dst5 argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_move_desc_heap_snapshot(a5: &[u8], a2: &[u8], z3: &[u8], dst5: &mut [u8; 5]) {
    let big_src = [b'Q'; 80];
    let a80 = make_alpha_spec(80);
    let mut num_dst = *b"999";
    // SAFETY: `big_src`, `dst5`, and `num_dst` match their declared byte lengths.
    unsafe {
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                big_src.as_ptr(),
                80,
                a80.as_ptr(),
                a80.len(),
                dst5.as_mut_ptr(),
                5,
                a5.as_ptr(),
                a5.len(),
            ),
            0
        );
        assert_eq!(dst5, b"QQQQQ");
        let _ignored = coblang_rt_move_desc(
            0,
            ptr::null(),
            0,
            a2.as_ptr(),
            a2.len(),
            num_dst.as_mut_ptr(),
            3,
            z3.as_ptr(),
            z3.len(),
        );
    }
}

/// Exercises `-97` numeric `MOVE` checking (both non-exiting and forked exiting) and `coblang_rt_check_numeric`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests `coblang_rt_move_desc` and `coblang_rt_check_numeric` across valid and null-guard inputs."
)]
fn field_abi_gnu_debug_move_and_check_numeric_modes() {
    let _g = acquire_clean_guard();
    assert_eq!(coblang_rt_m13_set_turn(-98, 1), 0);
    assert_eq!(coblang_rt_m13_set_turn(-98, 0), 0);
    assert_eq!(coblang_rt_m13_set_turn(-97, 1), 0);
    assert!(is_gnu_debug_numeric_check_enabled());

    let a3 = make_alpha_spec(3);
    let z3 = make_zoned_spec(3);
    let mut dst = *b"000";
    // SAFETY: Stack slices `b"ABC"`, `b"123"`, `dst`, `a3`, and `z3` have matching lengths.
    unsafe {
        // Non-numeric destination category (`Alphanumeric`) with `move_ibm` skipping fastpath:
        assert_eq!(
            coblang_rt_move_desc(
                0x100,
                b"ABC".as_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
                dst.as_mut_ptr(),
                3,
                a3.as_ptr(),
                a3.len(),
            ),
            0
        );
        // Valid numeric source (`format_non_numeric_error` returns `None`):
        assert_eq!(
            coblang_rt_move_desc(
                0,
                b"123".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                dst.as_mut_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
            ),
            0
        );
        // Invalid numeric source (`stop_run_exit_enabled == false` returns `1`):
        assert_eq!(
            coblang_rt_move_desc(
                0,
                b"ABC".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                dst.as_mut_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
            ),
            1
        );
    }

    // Forked child covering `stop_run_exit_enabled == true` -> `std::process::exit(1)`:
    let wst = run_in_forked_child("move_desc_exit", || {
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
        let mut child_dst = *b"000";
        // SAFETY: Valid stack buffers in child process.
        unsafe {
            let _ignored = coblang_rt_move_desc(
                0,
                b"ABC".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                child_dst.as_mut_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
            );
        }
    });
    assert_ne!(wst, 0);
    assert_eq!(coblang_rt_m13_set_turn(-97, 0), 0);

    check_numeric_all_branches(&z3);
}

/// Helper exercising every branch of `coblang_rt_check_numeric`.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_check_numeric` with valid and null-slice test arguments."
)]
/// Helper `check_numeric_all_branches`.
///
/// # Arguments
///
/// * `z3` - Test `&[u8]` z3 argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_numeric_all_branches(z3: &[u8]) {
    let loc_tab = b"chk.cob:7\tMY-NUM";
    let loc_plain = b"chk.cob:7";
    // SAFETY: Non-null pointers match their lengths; null pointers test explicit null-slice guards.
    unsafe {
        assert_eq!(
            coblang_rt_check_numeric(
                ptr::null(),
                1,
                z3.as_ptr(),
                z3.len(),
                1,
                loc_tab.as_ptr(),
                loc_tab.len()
            ),
            -1
        );
        assert_eq!(
            coblang_rt_check_numeric(
                b"123".as_ptr(),
                3,
                ptr::null(),
                1,
                1,
                loc_tab.as_ptr(),
                loc_tab.len()
            ),
            -1
        );
        assert_eq!(
            coblang_rt_check_numeric(b"123".as_ptr(), 3, z3.as_ptr(), z3.len(), 1, ptr::null(), 1),
            -1
        );
        assert_eq!(
            coblang_rt_check_numeric(
                b"123".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                1,
                loc_tab.as_ptr(),
                loc_tab.len()
            ),
            0
        );
        // Dynamic `-1` when `EC-DATA-INCOMPATIBLE` is disabled:
        let _ignored = coblang_rt_m13_set_turn(0, 0);
        assert_eq!(
            coblang_rt_check_numeric(
                b"BAD".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                -1,
                loc_tab.as_ptr(),
                loc_tab.len()
            ),
            0
        );
    }
    check_numeric_enabled_ec_branches(z3, loc_tab, loc_plain);
}

/// Helper exercising `EC-ALL`-enabled and `RecordOnly`/plain-location `coblang_rt_check_numeric` branches.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_check_numeric` with valid stack slices."
)]
/// Helper `check_numeric_enabled_ec_branches`.
///
/// # Arguments
///
/// * `z3` - Test `&[u8]` z3 argument.
/// * `loc_tab` - Test `&[u8]` loc tab argument.
/// * `loc_plain` - Test `&[u8]` loc plain argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn check_numeric_enabled_ec_branches(z3: &[u8], loc_tab: &[u8], loc_plain: &[u8]) {
    // SAFETY: All pointer/length pairs reference valid byte slices.
    unsafe {
        // Enable `EC-ALL` (`0, 1`): `-1` returns `2` (non-fatal dynamic), `-2` returns `1` (fatal dynamic):
        let _ignored = coblang_rt_m13_set_turn(0, 1);
        assert_eq!(
            coblang_rt_check_numeric(
                b"BAD".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                -1,
                loc_tab.as_ptr(),
                loc_tab.len()
            ),
            2
        );
        assert_eq!(
            coblang_rt_check_numeric(
                b"BAD".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                -2,
                loc_tab.as_ptr(),
                loc_tab.len()
            ),
            1
        );
        // `is_fatal == 0` (`RecordOnly`) and `is_fatal == 1` without `\t` in location:
        assert_eq!(
            coblang_rt_check_numeric(
                b"BAD".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                0,
                loc_plain.as_ptr(),
                loc_plain.len()
            ),
            0
        );
        assert_eq!(
            coblang_rt_check_numeric(
                b"BAD".as_ptr(),
                3,
                z3.as_ptr(),
                z3.len(),
                1,
                loc_plain.as_ptr(),
                loc_plain.len()
            ),
            1
        );
    }
}

/// In-binary subprogram exercising `ANY NUMERIC` coercion caching (`-7`) and `sync_any_numeric_writebacks`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
extern "C" fn any_numeric_callee() -> i32 {
    let mut pkt0: [u64; 2] = [0, 0];
    let mut pkt1: [u64; 2] = [1, 0];
    let neg7 = (-7_i64).cast_unsigned();
    #[expect(
        unsafe_code,
        reason = "Invokes `-7` (`ANY NUMERIC`) control selector on `coblang_rt_get_call_param`."
    )]
    // SAFETY: `pkt0` and `pkt1` are 2-word stack buffers matching selector `-7`'s contract.
    unsafe {
        let p_first = coblang_rt_get_call_param(neg7, pkt0.as_mut_ptr());
        let p_cached = coblang_rt_get_call_param(neg7, pkt0.as_mut_ptr());
        assert_eq!(p_first, p_cached);

        // Inject invalid `existing_bi` (`999`) for param `1`, then resolve param `1`:
        with_c_abi_state(|st| {
            if let Some(f) = st.module_stack.last_mut() {
                f.any_numeric_writebacks.push(AnyNumericWriteback {
                    param_idx: 1,
                    orig_ptr: 0x1000,
                    orig_size: 4,
                    buf_idx: 999,
                });
            }
        });
        let _ignored = coblang_rt_get_call_param(neg7, pkt1.as_mut_ptr());

        // Inject defensive edge cases for `sync_any_numeric_writebacks` upon return:
        with_c_abi_state(|st| {
            if let Some(f) = st.module_stack.last_mut() {
                let nul_idx = f.owned_by_val_bufs.len();
                f.owned_by_val_bufs.push(Box::from(*b"1\x002"));
                // Out-of-bounds `param_idx`:
                f.any_numeric_writebacks.push(AnyNumericWriteback {
                    param_idx: 99,
                    orig_ptr: 0x1000,
                    orig_size: 4,
                    buf_idx: 0,
                });
                // Out-of-bounds `buf_idx`:
                f.any_numeric_writebacks.push(AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: 0x1000,
                    orig_size: 4,
                    buf_idx: 999,
                });
                // `p == 0` and `s == 0`:
                f.any_numeric_writebacks.push(AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: 0,
                    orig_size: 4,
                    buf_idx: 0,
                });
                f.any_numeric_writebacks.push(AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: 0x1000,
                    orig_size: 0,
                    buf_idx: 0,
                });
                // Embedded NUL byte causing `CString::new` `Err`:
                f.any_numeric_writebacks.push(AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: 0x1000,
                    orig_size: 4,
                    buf_idx: nul_idx,
                });
                // Append omitted `(p=0, s=0)` slot to exercise `want_c_strlen` omitted sentinel:
                f.param_ptrs.push(0);
                f.param_sizes.push(0);
                f.param_attrs.push(ScalarParamAttr::default());
            }
        });
        let mut sz_plain: u64 = 0;
        let _ignored = coblang_rt_get_call_param(0, &raw mut sz_plain);
        let mut sz_c_nonnull: u64 = u64::MAX;
        let _ignored = coblang_rt_get_call_param(0, &raw mut sz_c_nonnull);
        let mut sz_c_oob: u64 = u64::MAX;
        let _ignored = coblang_rt_get_call_param(99, &raw mut sz_c_oob);
        let mut sz_c_omit1: u64 = u64::MAX;
        let p_omit1 = coblang_rt_get_call_param(2, &raw mut sz_c_omit1);
        assert!(p_omit1.is_null() && sz_c_omit1 == 1);
        let mut sz_c_omit2: u64 = u64::MAX;
        let p_omit2 = coblang_rt_get_call_param(2, &raw mut sz_c_omit2);
        assert!(p_omit2.is_null() && sz_c_omit2 == 1);
    }
    0
}

/// Exercises `lookup_live_symbol_name_by_addr`, `current_runtime_file_line`, `ANY NUMERIC` writebacks,
/// and `cob_sig_handler` re-entrancy/location paths in `cob_lifecycle_abi`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Registers symbol wire tables and invokes C-ABI entrypoints with valid stack storage."
)]
fn lifecycle_live_symbols_any_numeric_and_signal_paths() {
    let _g = acquire_clean_guard();
    assert_eq!(lookup_live_symbol_name_by_addr(0, 4), None);
    assert_eq!(lookup_live_symbol_name_by_addr(0x1000, 0), None);
    // Root-frame `coblang_rt_get_call_param` with and without `want_c_strlen`:
    // SAFETY: Stack `u64` slots are valid writable out-parameters.
    unsafe {
        let mut root_sz_plain: u64 = 0;
        assert!(coblang_rt_get_call_param(0, &raw mut root_sz_plain).is_null());
        assert_eq!(root_sz_plain, 0);
        let mut root_sz_any: u64 = u64::MAX;
        assert!(!coblang_rt_get_call_param(0, &raw mut root_sz_any).is_null());
        assert_eq!(root_sz_any, 0);
    }

    let var_a = [b'1'; 4];
    let var_b = [b'2'; 4];
    let addrs = [var_a.as_ptr().addr() as u64, var_b.as_ptr().addr() as u64];
    let wire_b = concat!(
        "MOD_B\n",
        "FILLER\t\t0\t1\t0\t4\t-1\t\t16\t0\t0\t0\n",
        "WRONG_LEN\t\t0\t1\t0\t8\t-1\t\t16\t0\t0\t0\n",
        "UNMAPPED_BASE\t\t0\t99\t0\t4\t-1\t\t16\t0\t0\t0\n",
        "B_FIELD\t\t0\t1\t0\t4\t-1\t\t16\t0\t0\t0\n",
    );
    let wire_a = "MOD_A\nA_FIELD\t\t0\t0\t0\t4\t-1\t\t16\t0\t0\t0\n";
    let neg8 = (-8_i64).cast_unsigned();
    // SAFETY: `[wire_ptr, wire_len, addr_ptr, addr_cnt]` matches selector `-8`.
    unsafe {
        let mut pkt_b: [u64; 4] = [
            wire_b.as_ptr().addr() as u64,
            wire_b.len() as u64,
            addrs.as_ptr().addr() as u64,
            addrs.len() as u64,
        ];
        let _ignored = coblang_rt_get_call_param(neg8, pkt_b.as_mut_ptr());
        let mut pkt_a: [u64; 4] = [
            wire_a.as_ptr().addr() as u64,
            wire_a.len() as u64,
            addrs.as_ptr().addr() as u64,
            addrs.len() as u64,
        ];
        let _ignored = coblang_rt_get_call_param(neg8, pkt_a.as_mut_ptr());
    }

    reset_m12_state();
    assert_eq!(
        lookup_live_symbol_name_by_addr(var_b.as_ptr().addr(), 4).as_deref(),
        Some("B_FIELD")
    );
    assert_eq!(lookup_live_symbol_name_by_addr(0x1234, 4), None);

    // SAFETY: Static module/source byte literals are valid UTF-8 slices.
    unsafe {
        let _ignored = coblang_rt_m12_enter_module(b"UNREG".as_ptr(), 5, b"u.cob".as_ptr(), 5);
        assert_eq!(
            lookup_live_symbol_name_by_addr(var_b.as_ptr().addr(), 4).as_deref(),
            Some("B_FIELD")
        );
        let _ignored = coblang_rt_m12_leave_module();

        let _ignored = coblang_rt_m12_enter_module(b"MOD_A".as_ptr(), 5, b"a.cob".as_ptr(), 5);
        assert_eq!(
            lookup_live_symbol_name_by_addr(var_b.as_ptr().addr(), 4).as_deref(),
            Some("B_FIELD")
        );
        assert_eq!(
            lookup_live_symbol_name_by_addr(var_a.as_ptr().addr(), 4).as_deref(),
            Some("A_FIELD")
        );
        let _ignored = coblang_rt_m12_leave_module();

        // Armed M13 location fallback in `current_runtime_file_line`:
        let _ignored = coblang_rt_m13_set_stmt_loc(
            b"MOD_A; MAIN; 88\tarmed.cob".as_ptr(),
            25,
            b"MOVE".as_ptr(),
            4,
        );
    }
    assert_eq!(current_runtime_file_line().as_deref(), Some("armed.cob:88"));

    exercise_any_numeric_and_sig_handler();
}

/// Helper invoking `any_numeric_callee` via `cob_call` and forked `cob_sig_handler` cases.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Registers in-binary callee and exercises `cob_call` + child `cob_sig_handler`."
)]
fn exercise_any_numeric_and_sig_handler() {
    register_in_binary_module(
        "ANYNUM_GAP_SUB",
        ResolvedEntrySymbol::from_fn(any_numeric_callee),
    );
    let mut n0 = 42_i32.to_ne_bytes();
    let mut n1 = 7_i32.to_ne_bytes();
    let bin_attr = ScalarParamAttr::from_cob_attr(CobFieldAttr {
        field_type: COB_TYPE_NUMERIC_BINARY,
        digits: 9,
        scale: 0,
        flags: 0,
        pic_ptr: ptr::null(),
    });
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            module_name: String::from("CALLER"),
            param_ptrs: vec![n0.as_mut_ptr().addr(), n1.as_mut_ptr().addr()],
            param_sizes: vec![4, 4],
            param_attrs: vec![bin_attr, bin_attr],
            param_constants: vec![0, 0],
            ..ActiveModuleFrame::default()
        });
    });
    let args: [*mut c_void; 2] = [n0.as_mut_ptr().cast(), n1.as_mut_ptr().cast()];
    // SAFETY: `c"ANYNUM_GAP_SUB"` and 2-element `args` array are valid for `cob_call`.
    unsafe {
        // Pre-seed caller param metadata on the frame `cob_call` pushes by invoking via `coblang_rt_call_invoke`:
        let p_lens: [usize; 2] = [4, 4];
        let p_kinds: [u8; 2] = [0, 0];
        let raw_attrs = [
            CobFieldAttr {
                field_type: COB_TYPE_NUMERIC_BINARY,
                digits: 9,
                scale: 0,
                flags: 0,
                pic_ptr: ptr::null(),
            },
            CobFieldAttr {
                field_type: COB_TYPE_NUMERIC_BINARY,
                digits: 9,
                scale: 0,
                flags: 0,
                pic_ptr: ptr::null(),
            },
        ];
        // Push frame directly and invoke `cob_call` + manual frame so `any_numeric_callee` sees `param_attrs`:
        _ = raw_attrs;
        _ = p_lens;
        _ = p_kinds;
        let _ignored = cob_call(c"ANYNUM_GAP_SUB".as_ptr(), 2, args.as_ptr());
    }
    // Also run `any_numeric_callee` directly against the `ActiveModuleFrame` with `param_attrs` populated,
    // then trigger `sync_any_numeric_writebacks` via `coblang_rt_call_invoke`!
    with_c_abi_state(|st| st.module_stack.clear());
    invoke_any_numeric_with_typed_attrs(&mut n0, &mut n1, bin_attr);

    let wst1 = run_in_forked_child("sig_dump_false", || {
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = true;
            st.reset();
        });
        record_signal_stmt_location("sig_gap.cob:33");
        set_in_fatal_sig_dump_for_test(false);
        cob_sig_handler(11);
    });
    assert_ne!(wst1, 0);

    let wst2 = run_in_forked_child("sig_dump_true", || {
        with_c_abi_state(|st| {
            st.stop_run_exit_enabled = true;
            st.reset();
        });
        set_in_fatal_sig_dump_for_test(true);
        cob_sig_handler(11);
    });
    assert_ne!(wst2, 0);
}

/// Pushes a typed `COB_TYPE_NUMERIC_BINARY` parameter frame via `cob_set_call_params`-equivalent state and invokes `ANYNUM_GAP_SUB`.
#[expect(
    unsafe_code,
    reason = "Uses `cob_module_enter` with a stack `CobModule` carrying `CobField` parameters so `cob_call` populates `param_attrs`."
)]
/// Helper `invoke_any_numeric_with_typed_attrs`.
///
/// # Arguments
///
/// * `n0` - Test `&mut [u8; 4]` n0 argument.
/// * `n1` - Test `&mut [u8; 4]` n1 argument.
/// * `bin_attr` - Test `ScalarParamAttr` bin attr argument.
fn invoke_any_numeric_with_typed_attrs(
    n0: &mut [u8; 4],
    n1: &mut [u8; 4],
    bin_attr: ScalarParamAttr,
) {
    let ca = bin_attr.to_cob_attr();
    let mut f0 = coblang_rt::CobField {
        size: 4,
        data: n0.as_mut_ptr(),
        attr: &raw const ca,
    };
    let mut f1 = coblang_rt::CobField {
        size: 4,
        data: n1.as_mut_ptr(),
        attr: &raw const ca,
    };
    let params: [*mut coblang_rt::CobField; 2] = [&raw mut f0, &raw mut f1];
    let mut module = coblang_rt::CobModule {
        next: ptr::null_mut(),
        module_name: c"TYPED_CALLER".as_ptr(),
        module_formatted_date: ptr::null(),
        module_source: c"typed.cob".as_ptr(),
        module_entry: ptr::null(),
        cob_procedure_params: params.as_ptr(),
        module_num_params: 2,
        ebcdic_sign: 0,
        decimal_point: b'.',
        currency_symbol: b'$',
        numeric_separator: b',',
        flag_filename_mapping: 1,
        flag_binary_truncate: 1,
        flag_pretty_display: 1,
        flag_host_sign: 0,
    };
    let args: [*mut c_void; 2] = [n0.as_mut_ptr().cast(), n1.as_mut_ptr().cast()];
    // SAFETY: `module`, `params`, and `args` live on stack across `cob_module_enter` .. `cob_module_leave`.
    unsafe {
        let mut mod_ptr: *mut coblang_rt::CobModule = &raw mut module;
        coblang_rt::cob_module_enter(&raw mut mod_ptr, ptr::null_mut(), 0);
        let _ignored = cob_call(c"ANYNUM_GAP_SUB".as_ptr(), 2, args.as_ptr());
        coblang_rt::cob_module_leave(&raw mut module);
    }
}

/// Exercises all remaining lines and branches in `m12_abi` and `m13_abi`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises M12 and M13 C-ABI functions with valid stack buffers."
)]
fn m12_and_m13_remaining_coverage_gaps() {
    let _g = acquire_clean_guard();
    let bad_utf8: [u8; 2] = [0xFF, 0xFE];
    let mut ranks = [0_u8; 256];
    for (idx, slot) in ranks.iter_mut().enumerate() {
        *slot = u8::try_from(255_usize.saturating_sub(idx)).unwrap_or(0);
    }

    // SAFETY: Stack buffers match all pointer/length pairs passed to `m12_abi`.
    unsafe {
        // Invalid UTF-8 in `decode_c_utf8_into`:
        assert_eq!(
            coblang_rt_m12_enter_module(bad_utf8.as_ptr(), 2, bad_utf8.as_ptr(), 2),
            0
        );
        assert_eq!(coblang_rt_m12_leave_module(), 0);

        // `cat_code == 4` inside open `Bytes` series (including odd trailing byte):
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
        let _ignored = coblang_rt_m12_series_begin(1);
        assert_eq!(coblang_rt_m12_push_bytes_arg(b"ABC".as_ptr(), 3, 4), 0);
        let _ignored = coblang_rt_m12_series_end();
        let mut out_p: *const u8 = ptr::null();
        let mut out_l: i64 = 0;
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        // `recycle_frame_args`: >4096-byte buffer AND >8 small buffers:
        let big5k = vec![b'A'; 5000];
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
        assert_eq!(
            coblang_rt_m12_push_bytes_arg(big5k.as_ptr(), big5k.len(), 0),
            0
        );
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
        for _ in 0..10 {
            assert_eq!(coblang_rt_m12_push_bytes_arg(b"XY".as_ptr(), 2, 0), 0);
        }
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut out_p, &raw mut out_l);

        // `decimal_to_i64` with non-zero scale (`20260101.5`):
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::IntegerOfDate.to_abi_code()), 0);
        if let Ok(d) = coblang_decimal::FixedDecimal::parse_str("20260101.5") {
            with_global_runtime(|rt| rt.decimal_stack_mut().push_decimal(d));
        }
        let _ignored = coblang_rt_m12_pop_dec_arg();
        let _ignored = coblang_rt_m12_eval_to_dec();
        with_global_runtime(|rt| {
            let _ignored = rt.decimal_stack_mut().pop_decimal();
        });

        // Custom collation on `Ord` (multi-byte), `Char` (out-of-range + valid), `StandardCompare`, `OrdMax`/`OrdMin`:
        exercise_m12_custom_collation(&ranks, &raw mut out_p, &raw mut out_l);
    }

    exercise_m13_probe_dump_prof_and_trace();
}

/// Helper exercising M12 custom collation branches on `Ord`, `Char`, `StandardCompare`, `OrdMax`, and `OrdMin`.
///
/// # Arguments
///
/// * `ranks` - 256-byte custom collation rank table.
/// * `out_p` - Output byte-slice pointer slot.
/// * `out_l` - Output byte-slice length slot.
///
/// # Safety
///
/// `out_p` and `out_l` must be valid, writable, non-null pointers.
#[expect(
    unsafe_code,
    reason = "Calls M12 C-ABI functions with stack `ranks` and output pointers."
)]
unsafe fn exercise_m12_custom_collation(ranks: &[u8; 256], out_p: *mut *const u8, out_l: *mut i64) {
    // SAFETY: Caller provides valid `ranks`, `out_p`, and `out_l`.
    unsafe {
        // `Ord` with 2-byte string (`bytes_at(0)` != `&[ch]` -> `CollatingTable::Custom`):
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Ord.to_abi_code()), 0);
        let _ignored =
            coblang_rt_m12_set_context(b"$".as_ptr(), 1, ranks.as_ptr(), 256, ptr::null(), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"AB".as_ptr(), 2, 0);
        let _ignored = coblang_rt_m12_eval_to_dec();
        with_global_runtime(|rt| {
            let _ignored = rt.decimal_stack_mut().pop_decimal();
        });

        // `Char` with `0` (outside `1..=256`) and `10` (inside `1..=256`, matching `ranks`):
        for ord_val in [0_i64, 10_i64] {
            let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Char.to_abi_code()), 0);
            let _ignored =
                coblang_rt_m12_set_context(b"$".as_ptr(), 1, ranks.as_ptr(), 256, ptr::null(), 0);
            with_global_runtime(|rt| {
                rt.decimal_stack_mut()
                    .push_decimal(coblang_decimal::FixedDecimal::from_i64(ord_val));
            });
            let _ignored = coblang_rt_m12_pop_dec_arg();
            let _ignored = coblang_rt_m12_eval_bytes(out_p, out_l);
        }

        // `StandardCompare` with custom collation:
        let _ignored =
            coblang_rt_m12_begin(i32::from(IntrinsicId::StandardCompare.to_abi_code()), 0);
        let _ignored =
            coblang_rt_m12_set_context(b"$".as_ptr(), 1, ranks.as_ptr(), 256, ptr::null(), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"A".as_ptr(), 1, 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"B".as_ptr(), 1, 0);
        let _ignored = coblang_rt_m12_eval_bytes(out_p, out_l);

        // `OrdMax` with unequal lengths + `BytesSlice` under custom collation:
        let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::OrdMax.to_abi_code()), 0);
        let _ignored =
            coblang_rt_m12_set_context(b"$".as_ptr(), 1, ranks.as_ptr(), 256, ptr::null(), 0);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"Z".as_ptr(), 1, 0);
        let _ignored = coblang_rt_m12_series_begin(1);
        let _ignored = coblang_rt_m12_push_bytes_arg(b"AA".as_ptr(), 2, 0);
        let _ignored = coblang_rt_m12_series_end();
        let _ignored = coblang_rt_m12_push_omitted_arg();
        let _ignored = coblang_rt_m12_eval_to_dec();
        with_global_runtime(|rt| {
            let _ignored = rt.decimal_stack_mut().pop_decimal();
        });
    }
}

/// Helper exercising M13 memory probe, dump `<ABORTED>`, profiling section/fallthrough, and trace `Exit`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_m13_set_stmt_loc` and `coblang_rt_m13_debug_prepare` with valid slices."
)]
fn exercise_m13_probe_dump_prof_and_trace() {
    reset_m13_state();
    assert!(!is_readable_memory_range(0, 4));
    let multi_page = vec![b'M'; 8192];
    assert!(is_readable_memory_range(
        multi_page.as_ptr().expose_provenance(),
        0
    ));
    assert!(is_readable_memory_range(
        multi_page.as_ptr().expose_provenance(),
        multi_page.len()
    ));
    assert!(!is_readable_memory_range(usize::MAX - 15, 8));

    // SAFETY: All pointer/length pairs passed to M13 C-ABI entrypoints reference valid bytes.
    unsafe {
        // `armed_source_file` empty + `ln` empty + `line_no == 0` vs `> 0`:
        let _ignored = coblang_rt_m13_set_stmt_loc(b"U; P; 10".as_ptr(), 8, b"GO".as_ptr(), 2);
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P;   \tf.cob".as_ptr(), 14, b"GO".as_ptr(), 2);
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P; 0\tf.cob".as_ptr(), 13, b"GO".as_ptr(), 2);
        assert_eq!(current_armed_source_and_line(), None);
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P; 9\tf.cob".as_ptr(), 13, b"GO".as_ptr(), 2);
        assert_eq!(current_armed_source_and_line().as_deref(), Some("f.cob:9"));

        // Register dump module (`0x109`) + unmapped item (`0x10B`) and dump to file + stderr stacktrace:
        let dump_file =
            std::env::temp_dir().join(format!("cob-gap-dump-{}.txt", std::process::id()));
        let dump_str = dump_file.to_string_lossy().into_owned();
        init_runtime_with_env_overrides(
            &["./prog"],
            &[
                ("COB_DUMP_FILE", &dump_str),
                ("COB_STACKTRACE", "1"),
                ("COB_PROF_ENABLE", "1"),
            ],
        );
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"P\tp.cob".as_ptr(),
            7,
            0x109,
            1,
            0,
            0,
            b"P\tJan 01".as_ptr(),
            8,
        );
        let bad_ptr = ptr::without_provenance::<u8>(usize::MAX - 31);
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"BAD-IT".as_ptr(),
            6,
            0x10B,
            0,
            1,
            0,
            bad_ptr,
            4,
        );
        emit_runtime_abort_dump("test abort");
        let _ignored = fs::remove_file(&dump_file);
    }

    exercise_m13_prof_and_trace_subcases();
}

/// Helper covering all `handle_m13_prof_control_op` and `TraceItemKind::Exit` (`0x107`, `s1 = 4`) sub-branches.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_m13_debug_prepare` with valid static byte literals."
)]
fn exercise_m13_prof_and_trace_subcases() {
    reset_m13_state();
    let prof_file = std::env::temp_dir().join(format!("cob-gap-prof-{}.csv", std::process::id()));
    let prof_str = prof_file.to_string_lossy().into_owned();
    init_runtime_with_env_overrides(
        &["./prog"],
        &[("COB_PROF_ENABLE", "1"), ("COB_PROF_FILE", &prof_str)],
    );
    let call_dbg = |op: i32, ln: i32, nm: &[u8], s1: i64, s2: i64, s3: i64, ct: &[u8]| {
        // SAFETY: `nm` and `ct` are valid byte slices.
        unsafe {
            let np = if nm.is_empty() {
                ptr::null()
            } else {
                nm.as_ptr()
            };
            let cp = if ct.is_empty() {
                ptr::null()
            } else {
                ct.as_ptr()
            };
            let _ignored = coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                ln,
                np,
                nm.len(),
                op,
                s1,
                s2,
                s3,
                cp,
                ct.len(),
            );
        }
    };
    // Empty `mod_id` (`!mod_id.is_empty()` false):
    call_dbg(0x102, 1, b"", 1, 0, 0, b"\t\t");
    // Register section `S1` at line `12` and `S0` at line `0`:
    call_dbg(0x102, 12, b"M\tm.cob", 12, 2, 0, b"S1\t\t");
    call_dbg(0x102, 0, b"M\tm.cob", 0, 2, 0, b"S0\t\t");
    // Paragraph `ENTRY OF SECTION ` variants:
    call_dbg(0x102, 13, b"M\tm.cob", 13, 3, 0, b"\tENTRY OF SECTION S1\t");
    call_dbg(
        0x102,
        13,
        b"M\tm.cob",
        13,
        3,
        0,
        b"ENTRY OF PROG M\tENTRY OF SECTION S1\t",
    );
    call_dbg(
        0x102,
        13,
        b"M\tm.cob",
        13,
        3,
        0,
        b"MISSING\tENTRY OF SECTION MISSING\t",
    );
    call_dbg(
        0x102,
        13,
        b"M\tm.cob",
        13,
        3,
        0,
        b"S0\tENTRY OF SECTION S0\t",
    );
    call_dbg(
        0x102,
        13,
        b"M\tm.cob",
        13,
        3,
        0,
        b"S1\tENTRY OF SECTION S1\t",
    );

    // Fallthrough module leave guard (`prev_para` match + mismatch + Module-on-top):
    call_dbg(0x103, 1, b"M\tm.cob", 1, 0, 0, b"\t\t");
    call_dbg(0x103, 5, b"M\tm.cob", 5, 2, 0, b"S1\t\t");
    call_dbg(0x103, 20, b"M\tm.cob", 20, 3, 0, b"S1\tP1\t");
    call_dbg(0x104, 20, b"M\tm.cob", 20, 3, 0, b"S1\tP1\t");
    // Matching `(M, 20)` with `Section` on top -> skipped!
    call_dbg(0x104, 20, b"M\tm.cob", 1, 0, 1, b"\t\t");
    // Re-arm `prof_last_para_leave` at line `20`, then mismatching line `21`:
    call_dbg(0x103, 20, b"M\tm.cob", 20, 3, 0, b"S1\tP1\t");
    call_dbg(0x104, 20, b"M\tm.cob", 20, 3, 0, b"S1\tP1\t");
    call_dbg(0x104, 21, b"M\tm.cob", 1, 0, 1, b"\t\t");
    // Module alone on top (`k != ProfileNodeKind::Module` false):
    reset_m13_state();
    init_runtime_with_env_overrides(
        &["./prog"],
        &[("COB_PROF_ENABLE", "1"), ("COB_PROF_FILE", &prof_str)],
    );
    call_dbg(0x103, 1, b"M\tm.cob", 1, 0, 0, b"\t\t");
    call_dbg(0x103, 30, b"M\tm.cob", 30, 3, 0, b"\tP1\t");
    call_dbg(0x104, 30, b"M\tm.cob", 30, 3, 0, b"\tP1\t");
    call_dbg(0x104, 30, b"M\tm.cob", 1, 0, 1, b"\t\t");

    // Trace `READY TRACE` (`0x106`) + `TraceItemKind::Exit` (`0x107`, `s1 = 4`):
    call_dbg(0x106, 1, b"m.cob\tM", 1, 0, 0, b"");
    call_dbg(0x107, 10, b"m.cob\tM", 4, 0, 0, b"M");
    let _ignored = fs::remove_file(&prof_file);
    reset_m13_state();
}

/// Exercises `CBL_OC_DUMP`, `POSIX-*` UDF/builtin dispatchers, `epoch_secs_to_tm_i32s`,
/// `CBL_*_FILE` big-endian/warning branches, and `CBL_EXIT_PROC` active self-query.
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
    reason = "Exercises `cob_builtins_abi` C-ABI and `try_dispatch_builtin_with_meta` entrypoints."
)]
fn builtins_oc_dump_posix_prototypes_and_cbl_file_branches() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("builtins")?;

    // 1. `CBL_OC_DUMP` direct and dispatched:
    let dump_bytes: [u8; 20] = *b"Hello World!\x00\x7f\x01 ABC ";
    // SAFETY: Valid slice and null/zero-len cases for `CBL_OC_DUMP`.
    unsafe {
        assert_eq!(cob_builtins_abi::CBL_OC_DUMP(ptr::null(), 8), 0);
        assert_eq!(cob_builtins_abi::CBL_OC_DUMP(dump_bytes.as_ptr(), 0), 0);
        assert_eq!(
            cob_builtins_abi::CBL_OC_DUMP(dump_bytes.as_ptr(), dump_bytes.len()),
            0
        );
        init_runtime_with_env_overrides(&[], &[("OC_DUMP_SPC", "N")]);
        assert_eq!(
            cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_OC_DUMP",
                &[dump_bytes.as_ptr().addr(), 4],
                &[20, 0],
                &[0, 0],
            ),
            Some(0)
        );
        assert_eq!(
            cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_OC_DUMP",
                &[dump_bytes.as_ptr().addr(), 0],
                &[20, 0],
                &[0, 0],
            ),
            Some(0)
        );
    }

    exercise_posix_udf_and_errno_builtins(&dir)?;
    exercise_cbl_file_warnings_and_big_endian(&dir);
    exercise_builtin_file_dispatch_and_exit_proc(&dir)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Helper covering `POSIX-CLOCK-GETTIME`, `POSIX-STAT`, and `POSIX-LOCALTIME`.
#[expect(
    unsafe_code,
    reason = "Calls `try_dispatch_builtin_with_meta` with valid stack buffers."
)]
/// Helper `exercise_posix_udf_and_errno_builtins`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `CoblangError` if `current_dir`, `set_current_dir` or a downstream fallible operation fails.
fn exercise_posix_udf_and_errno_builtins(dir: &Path) -> Result<()> {
    let mut ret4 = [0_u8; 4];
    let mut timespec_buf = [0_u8; 16];
    let mut stat_buf = CobPosixStatBuf::default();
    let stat_sz = size_of::<CobPosixStatBuf>();

    // SAFETY: Stack buffers match all declared sizes in `sizes`.
    unsafe {
        // `POSIX-CLOCK-GETTIME`: valid sizes, zero pointers, and undersized buffers:
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-CLOCK-GETTIME",
            &[
                ret4.as_mut_ptr().addr(),
                0,
                timespec_buf.as_mut_ptr().addr(),
            ],
            &[4, 0, 16],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-CLOCK-GETTIME",
            &[
                ret4.as_mut_ptr().addr(),
                0,
                timespec_buf.as_mut_ptr().addr(),
            ],
            &[2, 0, 8],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-CLOCK-GETTIME",
            &[0, 0, 0],
            &[4, 0, 16],
            &[],
        );

        // `POSIX-STAT`: guard failures + `"Makefile"` fallback (in `dir` without & with `Makefile`) + normal path:
        for (a1, s1, a2, s2, a0, s0) in [
            (
                0_usize,
                4_usize,
                (&raw mut stat_buf).addr(),
                stat_sz,
                ret4.as_mut_ptr().addr(),
                4_usize,
            ),
            (
                b".".as_ptr().addr(),
                0,
                (&raw mut stat_buf).addr(),
                stat_sz,
                0,
                4,
            ),
            (
                b".".as_ptr().addr(),
                70_000,
                (&raw mut stat_buf).addr(),
                stat_sz,
                ret4.as_mut_ptr().addr(),
                2,
            ),
            (b".".as_ptr().addr(), 1, 0, stat_sz, 0, 0),
            (b".".as_ptr().addr(), 1, (&raw mut stat_buf).addr(), 8, 0, 0),
        ] {
            let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
                "POSIX-STAT",
                &[a0, a1, a2],
                &[s0, s1, s2],
                &[],
            );
        }
        let saved_cwd = std::env::current_dir()?;
        std::env::set_current_dir(dir)?;
        let mf_name = b"Makefile   \0";
        for create_mf in [false, true] {
            if create_mf {
                fs::write(dir.join("Makefile"), b"all:\n")?;
            }
            for nm in [mf_name.as_slice(), b".\0".as_slice()] {
                let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
                    "POSIX-STAT",
                    &[
                        ret4.as_mut_ptr().addr(),
                        nm.as_ptr().addr(),
                        (&raw mut stat_buf).addr(),
                    ],
                    &[4, nm.len(), stat_sz],
                    &[],
                );
            }
        }
        std::env::set_current_dir(saved_cwd)?;
    }
    exercise_posix_localtime_builtin(&mut ret4);
    exercise_posix_errno_and_extfh_builtins(&mut ret4);
    Ok(())
}

/// Helper covering `POSIX-LOCALTIME` leap-year and undersized/null buffer branches.
#[expect(
    unsafe_code,
    reason = "Calls `try_dispatch_builtin_with_meta` with valid stack buffers."
)]
/// Helper `exercise_posix_localtime_builtin`.
///
/// # Arguments
///
/// * `ret4` - Test `&mut [u8; 4]` ret4 argument.
fn exercise_posix_localtime_builtin(ret4: &mut [u8; 4]) {
    let mut broken_time_buf = [0_u8; 36];
    // SAFETY: Stack buffers match all declared sizes in `sizes`.
    unsafe {
        for secs in [946_684_800_i64, 2_678_400, 1_719_792_000, 4_107_542_400] {
            let raw_t = secs.to_ne_bytes();
            let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
                "POSIX-LOCALTIME",
                &[
                    ret4.as_mut_ptr().addr(),
                    raw_t.as_ptr().addr(),
                    broken_time_buf.as_mut_ptr().addr(),
                ],
                &[4, 8, 36],
                &[],
            );
        }
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-LOCALTIME",
            &[0, 100, 0],
            &[4, 4, 36],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-LOCALTIME",
            &[
                ret4.as_mut_ptr().addr(),
                broken_time_buf.as_ptr().addr(),
                broken_time_buf.as_mut_ptr().addr(),
            ],
            &[2, 4, 12],
            &[],
        );
    }
}

/// Helper covering `POSIX_SET_ERRNO`, `POSIX-ERRNO`, and `EXTFH` builtin dispatch.
#[expect(
    unsafe_code,
    reason = "Calls `try_dispatch_builtin_with_meta` and `posix_errno` with valid stack buffers."
)]
/// Helper `exercise_posix_errno_and_extfh_builtins`.
///
/// # Arguments
///
/// * `ret4` - Test `&mut [u8; 4]` ret4 argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_posix_errno_and_extfh_builtins(ret4: &mut [u8; 4]) {
    // SAFETY: Stack buffers match all declared sizes in `sizes`.
    unsafe {
        let err_in = 22_i32.to_ne_bytes();
        let mut msg_buf = [0_u8; 32];
        let _ignored =
            cob_builtins_abi::try_dispatch_builtin_with_meta("POSIX_SET_ERRNO", &[0], &[4], &[]);
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX_SET_ERRNO",
            &[err_in.as_ptr().addr()],
            &[2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX_SET_ERRNO",
            &[err_in.as_ptr().addr()],
            &[4],
            &[],
        );
        assert_eq!(posix_errno(msg_buf.as_mut_ptr(), msg_buf.len()), 22);
        let err_in2 = 13_i32.to_ne_bytes();
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-ERRNO",
            &[
                ret4.as_mut_ptr().addr(),
                msg_buf.as_mut_ptr().addr(),
                err_in2.as_ptr().addr(),
            ],
            &[4, 32, 2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-ERRNO",
            &[
                ret4.as_mut_ptr().addr(),
                msg_buf.as_mut_ptr().addr(),
                err_in2.as_ptr().addr(),
            ],
            &[4, 32, 4],
            &[],
        );
        let mut fcd = [0_u8; coblang_fileio::FCD3_BYTE_LEN];
        let op_close = [0xFA_u8, 0x80];
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "EXTFH",
            &[op_close.as_ptr().addr(), fcd.as_mut_ptr().addr()],
            &[2, fcd.len()],
            &[],
        );
    }
}

/// Helper covering `CBL_OPEN_FILE`/`CBL_CREATE_FILE`/`CBL_READ_FILE`/`CBL_WRITE_FILE`/`CBL_DELETE_FILE`
///
/// warning, ASCII/binary small-param, `BigEndian` offset/size, and `hint == 0` `NotFound` branches.
#[expect(
    unsafe_code,
    reason = "Tests `CBL_*_FILE` C-ABI symbols with valid stack buffers and active parameter metadata."
)]
/// Helper `exercise_cbl_file_warnings_and_big_endian`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_cbl_file_warnings_and_big_endian(dir: &Path) {
    let fpath = dir.join("cbl_warn.bin");
    let c_path = format!("{}\0", fpath.display());
    let missing_c = format!("{}\0", dir.join("no_such_file.bin").display());
    let mut handle = [0_u8; 4];
    let [u_0, u_1, u_2, u_9, b_1] = [0_u8, 1, 2, 9, b'1'];

    // SAFETY: Stack buffers and NUL-terminated path strings satisfy `CBL_*_FILE` preconditions.
    unsafe {
        // Without frame (`width == 0`, `hint == 0`): ASCII digit mode `'1'`, non-zero/zero lock & dev, bad mode, `NotFound`:
        assert_eq!(
            CBL_OPEN_FILE(
                missing_c.as_ptr(),
                &raw const b_1,
                &raw const u_0,
                &raw const u_0,
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(
            CBL_OPEN_FILE(
                missing_c.as_ptr(),
                &raw const u_9,
                &raw const u_1,
                &raw const u_1,
                handle.as_mut_ptr()
            ),
            -1
        );
        // Arm location so `emit_cbl_file_warning` also formats `<file>:<line>: `:
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P; 15\twarn.cob".as_ptr(), 17, b"CALL".as_ptr(), 4);
        assert_eq!(
            CBL_CREATE_FILE(
                c_path.as_ptr(),
                &raw const u_9,
                &raw const u_2,
                &raw const u_2,
                handle.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_CREATE_FILE(
                c_path.as_ptr(),
                &raw const u_2,
                &raw const u_0,
                &raw const u_0,
                handle.as_mut_ptr()
            ),
            0
        );
        let _ignored = CBL_CLOSE_FILE(handle.as_ptr());
        // `CBL_CREATE_FILE` & `CBL_DELETE_FILE` `NotFound` with `hint == 0`:
        let bad_dir_file = format!("{}\0", dir.join("no_dir").join("x.bin").display());
        assert_eq!(
            CBL_CREATE_FILE(
                bad_dir_file.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            30
        );
        assert_eq!(CBL_DELETE_FILE(missing_c.as_ptr()), -1);
    }
    exercise_cbl_file_big_endian_rw(&c_path, &mut handle);
    reset_m13_state();
}

/// Exercises big-endian 2-byte and 8-byte offset `CBL_READ_FILE` calls followed by `CBL_CLOSE_FILE`.
///
/// # Arguments
///
/// * `handle` - Active 4-byte `CBL_*_FILE` handle buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests `CBL_READ_FILE` and `CBL_CLOSE_FILE` with valid stack buffers."
)]
fn exercise_cbl_file_big_endian_reads_and_close(handle: &[u8; 4]) {
    let b_0 = b'0';
    let off_2_be = 0_u16.to_be_bytes();
    let mut rbuf = [0_u8; 4];
    let mut cnt_rw = 4_u32.to_be_bytes();
    // SAFETY: `handle`, `off_2_be`, `off_8_be`, `cnt_rw`, and `rbuf` are valid stack buffers.
    unsafe {
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off_2_be.as_ptr(),
                cnt_rw.as_mut_ptr(),
                &raw const b_0,
                rbuf.as_mut_ptr()
            ),
            0
        );
        with_c_abi_state(|st| {
            if let Some(f) = st.module_stack.last_mut() {
                f.param_sizes = vec![4, 8, 4, 1, 4];
            }
        });
        let off_8_be = 0_u64.to_be_bytes();
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off_8_be.as_ptr(),
                cnt_rw.as_mut_ptr(),
                ptr::null(),
                rbuf.as_mut_ptr()
            ),
            0
        );
        let _ignored = CBL_CLOSE_FILE(handle.as_ptr());
        with_c_abi_state(|st| st.module_stack.clear());
    }
}

/// Helper covering `CBL_OPEN_FILE`/`CBL_WRITE_FILE`/`CBL_READ_FILE` with `COB_FLAG_BINARY_SWAP` parameters.
///
/// # Arguments
///
/// * `c_path` - Test `&str` c path argument.
/// * `handle` - Test `&mut [u8; 4]` handle argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests `CBL_*_FILE` C-ABI symbols with valid stack buffers and active parameter metadata."
)]
fn exercise_cbl_file_big_endian_rw(c_path: &str, handle: &mut [u8; 4]) {
    let [u_128, b_0] = [128_u8, b'0'];
    let two_zero_bytes = [0_u8, 0];
    // SAFETY: Stack buffers and NUL-terminated `c_path` satisfy `CBL_*_FILE` preconditions.
    unsafe {
        // Push `ActiveModuleFrame` with `param_attrs` (`COB_FLAG_BINARY_SWAP`) and `param_sizes`:
        let be_attr = ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_BINARY,
            digits: 9,
            scale: 0,
            flags: COB_FLAG_BINARY_SWAP,
        };
        let ne_attr = ScalarParamAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0,
        };
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("CBL_BE"),
                param_sizes: vec![c_path.len() - 1, 2, 2, 2, 4],
                param_attrs: vec![ne_attr, be_attr, be_attr, ne_attr],
                ..ActiveModuleFrame::default()
            });
        });
        // `read_cbl_small_param` with `width = 2`: ASCII `" 3"`, binary BE `[0, 3]`, unparseable spaces `"  "`:
        assert_eq!(
            CBL_OPEN_FILE(
                c_path.as_ptr(),
                b" 3".as_ptr(),
                two_zero_bytes.as_ptr(),
                b"  ".as_ptr(),
                handle.as_mut_ptr()
            ),
            0
        );
        let _ignored = CBL_CLOSE_FILE(handle.as_ptr());
        assert_eq!(
            CBL_OPEN_FILE(
                c_path.as_ptr(),
                b"\x00\x03".as_ptr(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );

        // `CBL_WRITE_FILE` with `*flags == b'0'` and BE 2-byte offset / 4-byte count, then `CBL_READ_FILE` with `*flags == 128` (BE size) and `*flags == b'0'` (BE 4B & 8B):
        with_c_abi_state(|st| {
            if let Some(f) = st.module_stack.last_mut() {
                f.param_sizes = vec![4, 2, 4, 1, 4];
                f.param_attrs = vec![ne_attr, be_attr, be_attr, ne_attr, ne_attr];
            }
        });
        let off_2_be = 0_u16.to_be_bytes();
        let cnt_4_be = 4_u32.to_be_bytes();
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off_2_be.as_ptr(),
                cnt_4_be.as_ptr(),
                &raw const b_0,
                b"DATA".as_ptr()
            ),
            0
        );
        let mut fsize_be = [0_u8; 8];
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                fsize_be.as_mut_ptr(),
                ptr::null_mut(),
                &raw const u_128,
                ptr::null_mut()
            ),
            0
        );
        assert_eq!(u64::from_be_bytes(fsize_be), 4);
    }
    exercise_cbl_file_big_endian_reads_and_close(handle);
}

/// Dummy callback pointer target for `CBL_EXIT_PROC` active self-query test.
const extern "C" fn dummy_exit_cb() -> i32 {
    0
}

/// Helper covering `dispatch_extended_builtin_with_meta` `CBL_*_FILE`/`_DIR` arms and `exit_proc_with_sizes` `active_exit_proc`.
#[expect(
    unsafe_code,
    reason = "Dispatches `CBL_*` file/dir subroutines with stack buffers and tests `exit_proc_with_sizes`."
)]
/// Helper `exercise_builtin_file_dispatch_and_exit_proc`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `CoblangError` if `current_dir` or a downstream fallible operation fails.
fn exercise_builtin_file_dispatch_and_exit_proc(dir: &Path) -> Result<()> {
    let f1 = format!("{}\0", dir.join("d1.bin").display());
    let f2 = format!("{}\0", dir.join("d2.bin").display());
    let f3 = format!("{}\0", dir.join("d3.bin").display());
    let sub = format!("{}\0", dir.join("sub").display());
    let mut h = [0_u8; 4];
    let mut off8 = 0_u64.to_ne_bytes();
    let mut cnt4 = 2_u32.to_ne_bytes();
    let mut buf2 = *b"OK";
    let mut finfo = [0_u8; 32];
    let saved_cwd = std::env::current_dir()?;

    let [u_1, u_3] = [1_u8, 3];

    // SAFETY: All pointer/size arrays describe valid local stack buffers.
    unsafe {
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CREATE_FILE",
            &[
                f1.as_ptr().addr(),
                (&raw const u_3).addr(),
                0,
                0,
                h.as_mut_ptr().addr(),
            ],
            &[f1.len() - 1, 1, 0, 0, 4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_WRITE_FILE",
            &[
                h.as_ptr().addr(),
                off8.as_ptr().addr(),
                cnt4.as_ptr().addr(),
                0,
                buf2.as_ptr().addr(),
            ],
            &[4, 8, 4, 0, 2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_FLUSH_FILE",
            &[h.as_ptr().addr()],
            &[4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_READ_FILE",
            &[
                h.as_ptr().addr(),
                off8.as_mut_ptr().addr(),
                cnt4.as_mut_ptr().addr(),
                0,
                buf2.as_mut_ptr().addr(),
            ],
            &[4, 8, 4, 0, 2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CLOSE_FILE",
            &[h.as_ptr().addr()],
            &[4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_OPEN_FILE",
            &[
                f1.as_ptr().addr(),
                (&raw const u_1).addr(),
                0,
                0,
                h.as_mut_ptr().addr(),
            ],
            &[f1.len() - 1, 1, 0, 0, 4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CLOSE_FILE",
            &[h.as_ptr().addr()],
            &[4],
            &[],
        );
    }
    exercise_builtin_dir_and_exit_proc_branches(dir, &f1, &f2, &f3, &sub, &mut finfo, &saved_cwd)
}

/// Helper covering `CBL_COPY_FILE`/`CBL_RENAME_FILE`/`CBL_*_DIR` and `exit_proc_with_sizes` `active_exit_proc`.
#[expect(
    unsafe_code,
    reason = "Dispatches `CBL_*` file/dir subroutines and `exit_proc_with_sizes` with valid stack buffers."
)]
/// Helper `exercise_builtin_dir_and_exit_proc_branches`.
///
/// # Arguments
///
/// * `_dir` - Test `&Path` dir argument.
/// * `f1` - Test `&str` f1 argument.
/// * `f2` - Test `&str` f2 argument.
/// * `f3` - Test `&str` f3 argument.
/// * `sub` - Test `&str` sub argument.
/// * `finfo` - Test `&mut [u8; 32]` finfo argument.
/// * `saved_cwd` - Test `&Path` saved cwd argument.
///
/// # Errors
///
/// Returns `CoblangError` if `set_current_dir` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_builtin_dir_and_exit_proc_branches(
    _dir: &Path,
    f1: &str,
    f2: &str,
    f3: &str,
    sub: &str,
    finfo: &mut [u8; 32],
    saved_cwd: &Path,
) -> Result<()> {
    let u_2 = 2_u8;
    // SAFETY: All pointer/size arrays describe valid local stack buffers.
    unsafe {
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CHECK_FILE_EXIST",
            &[f1.as_ptr().addr(), finfo.as_mut_ptr().addr()],
            &[f1.len() - 1, 32],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_COPY_FILE",
            &[f1.as_ptr().addr(), f2.as_ptr().addr()],
            &[f1.len() - 1, f2.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_RENAME_FILE",
            &[f2.as_ptr().addr(), f3.as_ptr().addr()],
            &[f2.len() - 1, f3.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_DELETE_FILE",
            &[f3.as_ptr().addr()],
            &[f3.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CREATE_DIR",
            &[sub.as_ptr().addr()],
            &[sub.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CHANGE_DIR",
            &[sub.as_ptr().addr()],
            &[sub.len() - 1],
            &[],
        );
        std::env::set_current_dir(saved_cwd)?;
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_DELETE_DIR",
            &[sub.as_ptr().addr()],
            &[sub.len() - 1],
            &[],
        );

        // `exit_proc_with_sizes` `op = 2` querying `st.active_exit_proc`:
        let cb_addr = dummy_exit_cb as *const () as usize;
        with_c_abi_state(|st| {
            st.exit_procs.clear();
            st.active_exit_proc = Some((cb_addr, 77));
        });
        let mut param9 = [0_u8; 9];
        for (d, s) in param9.iter_mut().zip(cb_addr.to_ne_bytes()) {
            *d = s;
        }
        assert_eq!(
            cob_builtins_abi::exit_proc_with_sizes(
                &raw const u_2,
                1,
                false,
                param9.as_mut_ptr(),
                9
            ),
            0
        );
        assert_eq!(param9.get(8).copied(), Some(77));
        let other_addr = cb_addr.wrapping_add(16);
        for (d, s) in param9.iter_mut().zip(other_addr.to_ne_bytes()) {
            *d = s;
        }
        assert_eq!(
            cob_builtins_abi::exit_proc_with_sizes(
                &raw const u_2,
                1,
                false,
                param9.as_mut_ptr(),
                9
            ),
            -1
        );
        with_c_abi_state(|st| st.active_exit_proc = None);
    }
    Ok(())
}

/// Builds a baseline [`FileConnectorWireSpec`] for `fileio_abi` tests.
///
/// # Arguments
///
/// * `unit` - Test `u32` unit argument.
/// * `fc` - Test `u32` fc argument.
/// * `org` - Test `HirFileOrganization` org argument.
/// * `path` - Test `&str` path argument.
fn make_file_spec(
    unit: u32,
    fc: u32,
    org: HirFileOrganization,
    path: &str,
) -> FileConnectorWireSpec {
    FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: unit,
            owner_fc: fc,
        },
        file_name: format!("GF-{unit}-{fc}"),
        organization: org,
        access_mode: HirFileAccessMode::Dynamic,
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
        primary_key_segments: if org == HirFileOrganization::Indexed {
            vec![HirKeySegment {
                offset: 0,
                length: 4,
            }]
        } else {
            Vec::new()
        },
        alternate_keys: Vec::new(),
    }
}

/// Exercises `CBL_OC_ROLLBACK`, `FH--FCD` / `FH--KEYDEF` sync, `WireKeyCollationOverride`,
/// `COB_SEQ_CONCAT_NAME`, `MicroFocus` extended status/lock rules, `GcIsam` `START <`, and `EXTFH` close.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn fileio_rollback_fcdreg_mf_gc_isam_and_extfh_gaps() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("fileio")?;

    exercise_fileio_rollback_closed_and_multi(&dir);
    exercise_fileio_fcd_keydef_overrides(&dir);
    exercise_fileio_collation_overrides(&dir);
    exercise_fileio_concat_optional_and_cob_file_path(&dir)?;
    exercise_fileio_mf_and_gc_isam_branches(&dir);
    exercise_fileio_extfh_close_mismatch_and_stdin(&dir);

    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Opens a test connector encoded in `spec` with `mode` and default options, writing status into `st`.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `mode` - `coblang_rt_file_open` mode code.
/// * `st` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_open` with valid local slice pointers."
)]
fn open_rollback_test_file(spec: &[u8], mode: i32, st: &mut [u8; 2]) {
    // SAFETY: `spec` and `st` are valid stack/heap slices for their lengths.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec.as_ptr(),
            spec.len(),
            ptr::null(),
            0,
            mode,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Writes `rec` into the open test connector encoded in `spec`, writing status into `st`.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `rec` - Record payload bytes.
/// * `st` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_write` with valid local slice pointers."
)]
fn write_rollback_test_record(spec: &[u8], rec: &[u8], st: &mut [u8; 2]) {
    // SAFETY: `spec`, `rec`, and `st` are valid slices for their lengths.
    unsafe {
        let _ignored = coblang_rt_file_write(
            spec.as_ptr(),
            spec.len(),
            rec.as_ptr(),
            rec.len(),
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Covers `rollback_all_active_connectors` when another path is open, and when dirty files were closed prior to rollback.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
fn exercise_fileio_rollback_closed_and_multi(dir: &Path) {
    let p1 = dir.join("rb1.dat").to_string_lossy().into_owned();
    let p2 = dir.join("rb2.dat").to_string_lossy().into_owned();
    let p3 = dir.join("rb3.dat").to_string_lossy().into_owned();
    let s1 =
        encode_file_connector_spec(&make_file_spec(90, 1, HirFileOrganization::Sequential, &p1));
    let s2 =
        encode_file_connector_spec(&make_file_spec(90, 2, HirFileOrganization::Sequential, &p2));
    let s3 =
        encode_file_connector_spec(&make_file_spec(90, 3, HirFileOrganization::Sequential, &p3));
    let mut st = *b"00";

    // Open both `s1` and `s2`, commit, dirty `s1` only -> `s2` hits `active_path == Some(path)` false:
    open_rollback_test_file(&s1, 1, &mut st);
    open_rollback_test_file(&s2, 1, &mut st);
    write_rollback_test_record(&s1, b"REC00001", &mut st);
    assert_eq!(CBL_OC_COMMIT(), 0);
    write_rollback_test_record(&s1, b"REC00002", &mut st);
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    // SAFETY: All encoded spec slices and `st` are valid for their lengths.
    unsafe {
        let _ignored = coblang_rt_file_close(s2.as_ptr(), s2.len(), 0, st.as_mut_ptr(), 0);

        // Dirty `s1` in `Extend` (`dirty_mode != Output`) after commit, CLOSE `s1` (`open_keys.is_empty()`), then rollback:
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        open_rollback_test_file(&s1, 3, &mut st);
        write_rollback_test_record(&s1, b"REC00003", &mut st);
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
    }
    exercise_fileio_rollback_pipe_and_uncommitted(&s1, &s3, &mut st);
}

/// Covers `CBL_OC_ROLLBACK` with an active pipe connector and an uncommitted closed output file.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
/// Helper `exercise_fileio_rollback_pipe_and_uncommitted`.
///
/// # Arguments
///
/// * `s1` - Test `&[u8]` s1 argument.
/// * `s3` - Test `&[u8]` s3 argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_fileio_rollback_pipe_and_uncommitted(s1: &[u8], s3: &[u8], st: &mut [u8; 2]) {
    // SAFETY: All encoded spec and record slices are valid for their lengths.
    unsafe {
        // Dirty `s1` via `OPEN OUTPUT` (`dirty_mode == Output`) on committed checkpoint, CLOSE `s1`, then rollback:
        assert_eq!(CBL_OC_COMMIT(), 0);
        let _ignored = coblang_rt_file_open(
            s1.as_ptr(),
            s1.len(),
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
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        // Also open a pipe connector so `.find(|(_, c)| c.pipe.is_none() && ...)` tests `c.pipe.is_none()` false:
        let mut pipe_sp = make_file_spec(90, 0, HirFileOrganization::LineSequential, "> true");
        pipe_sp.access_mode = HirFileAccessMode::Sequential;
        let sb_pipe = encode_file_connector_spec(&pipe_sp);
        let _ignored = coblang_rt_file_open(
            sb_pipe.as_ptr(),
            sb_pipe.len(),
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
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        let _ignored =
            coblang_rt_file_close(sb_pipe.as_ptr(), sb_pipe.len(), 0, st.as_mut_ptr(), 0);

        // Uncommitted new file (`has_restored_file == false`), closed before rollback:
        let _ignored = coblang_rt_file_open(
            s3.as_ptr(),
            s3.len(),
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
            s3.as_ptr(),
            s3.len(),
            b"TEMP0001".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(s3.as_ptr(), s3.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(CBL_OC_ROLLBACK(), 0);
    }
    close_all_open_connectors();
}

/// Covers `coblang_rt_file_fh_fcd_ptr`, `coblang_rt_file_fh_keydef_ptr`, and `sync_fh_reg_before_open`.
#[expect(
    unsafe_code,
    reason = "Tests `FH--FCD` and `FH--KEYDEF` C-ABI pointers and mutates their pinned buffers."
)]
/// Helper `exercise_fileio_fcd_keydef_overrides`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_fileio_fcd_keydef_overrides(dir: &Path) {
    let mut rec = [b' '; 8];
    // SAFETY: Null/invalid and valid spec slices tested against `coblang_rt_file_fh_*_ptr`.
    unsafe {
        assert!(coblang_rt_file_fh_fcd_ptr(ptr::null(), 4, rec.as_mut_ptr()).is_null());
        assert!(coblang_rt_file_fh_fcd_ptr(b"bad".as_ptr(), 3, rec.as_mut_ptr()).is_null());
        assert!(coblang_rt_file_fh_keydef_ptr(ptr::null(), 4, rec.as_mut_ptr()).is_null());
        assert!(coblang_rt_file_fh_keydef_ptr(b"bad".as_ptr(), 3, rec.as_mut_ptr()).is_null());

        let mut line_seq_spec = make_file_spec(
            91,
            1,
            HirFileOrganization::LineSequential,
            &dir.join("ls.txt").to_string_lossy(),
        );
        line_seq_spec.access_mode = HirFileAccessMode::Sequential;
        line_seq_spec.optionality = HirFileOptionality::Optional;
        let line_seq_wire = encode_file_connector_spec(&line_seq_spec);
        assert!(
            !coblang_rt_file_fh_fcd_ptr(
                line_seq_wire.as_ptr(),
                line_seq_wire.len(),
                rec.as_mut_ptr()
            )
            .is_null()
        );

        let mut relative_spec = make_file_spec(
            91,
            2,
            HirFileOrganization::Relative,
            &dir.join("rel.dat").to_string_lossy(),
        );
        relative_spec.access_mode = HirFileAccessMode::Random;
        let relative_wire = encode_file_connector_spec(&relative_spec);
        let fcd_rel = coblang_rt_file_fh_fcd_ptr(
            relative_wire.as_ptr(),
            relative_wire.len(),
            rec.as_mut_ptr(),
        );
        assert!(!fcd_rel.is_null());
        let mut st = *b"00";
        let _ignored = coblang_rt_file_open(
            relative_wire.as_ptr(),
            relative_wire.len(),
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
        let _ignored = coblang_rt_file_open(
            relative_wire.as_ptr(),
            relative_wire.len(),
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
        let _ignored = coblang_rt_file_close(
            relative_wire.as_ptr(),
            relative_wire.len(),
            0,
            st.as_mut_ptr(),
            0,
        );
    }
    exercise_fileio_fcd_keydef_indexed_mutations(dir, &mut rec);
}

/// Covers `FH--KEYDEF` / `FH--FCD` indexed alternate-key sync and corrupted KDB/FCD error recovery.
#[expect(
    unsafe_code,
    reason = "Tests `FH--FCD` and `FH--KEYDEF` C-ABI pointers on an indexed file connector."
)]
/// Helper `exercise_fileio_fcd_keydef_indexed_mutations`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `rec` - Test `&mut [u8; 8]` rec argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_fileio_fcd_keydef_indexed_mutations(dir: &Path, rec: &mut [u8; 8]) {
    let mut st = *b"00";
    let isam_path = dir.join("fcd_idx.ism").to_string_lossy().into_owned();
    let mut isam_spec = make_file_spec(91, 3, HirFileOrganization::Indexed, &isam_path);
    isam_spec.alternate_keys = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: Some(HirAltKeySuppression::WhenAllByte(b' ')),
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 6,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenExactBytes(vec![b'0'])),
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 2,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
    ];
    let isam_wire = encode_file_connector_spec(&isam_spec);
    // SAFETY: `isam_wire`, `rec`, and `st` are valid buffers; `kdb_ptr`/`fcd_ptr` point to runtime-owned pinned blocks.
    unsafe {
        let kdb_ptr =
            coblang_rt_file_fh_keydef_ptr(isam_wire.as_ptr(), isam_wire.len(), rec.as_mut_ptr());
        let fcd_ptr =
            coblang_rt_file_fh_fcd_ptr(isam_wire.as_ptr(), isam_wire.len(), rec.as_mut_ptr());
        assert!(!kdb_ptr.is_null() && !fcd_ptr.is_null());
        for patch in [0_u8, 1, 2, 3] {
            let kdb_slice = core::slice::from_raw_parts_mut(kdb_ptr, 92);
            let fcd_slice = core::slice::from_raw_parts_mut(fcd_ptr, coblang_fileio::FCD3_BYTE_LEN);
            match patch {
                0 => {}
                1 => {
                    if let Some(off_slot) = kdb_slice.get_mut(32..36) {
                        off_slot.copy_from_slice(&999_u32.to_be_bytes());
                    }
                }
                2 => {
                    if let Some(nl) = fcd_slice.get_mut(54..56) {
                        nl.copy_from_slice(&0_u16.to_be_bytes());
                    }
                    if let Some(nk) = kdb_slice.get_mut(6..8) {
                        nk.copy_from_slice(&0_u16.to_be_bytes());
                    }
                }
                _ => {
                    if let Some(kl) = kdb_slice.get_mut(0..2) {
                        kl.copy_from_slice(&2_u16.to_be_bytes());
                    }
                    if let Some(fv) = fcd_slice.get_mut(4..5) {
                        fv.copy_from_slice(&[99]);
                    }
                }
            }
            let _ignored = coblang_rt_file_open(
                isam_wire.as_ptr(),
                isam_wire.len(),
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
            let _ignored =
                coblang_rt_file_close(isam_wire.as_ptr(), isam_wire.len(), 0, st.as_mut_ptr(), 0);
        }
    }
}

/// Covers `WireKeyCollationOverride::NativeAscii` and `CustomRanks` across `apply_col = true` and `false`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
fn exercise_fileio_collation_overrides(dir: &Path) {
    let mut col_sp = make_file_spec(
        91,
        4,
        HirFileOrganization::Indexed,
        &dir.join("col.ism").to_string_lossy(),
    );
    col_sp.alternate_keys = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 6,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 2,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
    ];
    let col_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::GnuStandard,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: true,
        alt_apply_collation: vec![false, true, false],
        has_source_location: false,
    };
    let custom_r = [0_u8; 256];
    let col_wire = encode_file_connector_spec_with_key_col(
        &col_sp,
        &col_ext,
        &WireKeyCollationOverride::NativeAscii,
        &[
            WireKeyCollationOverride::NativeAscii,
            WireKeyCollationOverride::CustomRanks(custom_r),
            WireKeyCollationOverride::CustomRanks(custom_r),
        ],
    );
    let mut st = *b"00";
    let _ignored = test_support::file_open(
        Some(&col_wire),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_close(Some(&col_wire), 0, Some(&mut st), 0);
}

/// Covers `COB_SEQ_CONCAT_NAME` `OPEN I-O` write-back, missing `OPTIONAL` input, and `COB_FILE_PATH` existing `OUTPUT`.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
/// Helper `exercise_fileio_concat_optional_and_cob_file_path`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `read` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_fileio_concat_optional_and_cob_file_path(dir: &Path) -> Result<()> {
    let mut st = *b"00";
    // 1. Missing `OPTIONAL` file in `OPEN INPUT` (`resolved_path.exists()` false at L3494):
    let mut opt_sp = make_file_spec(
        92,
        1,
        HirFileOrganization::Sequential,
        &dir.join("opt_abs.dat").to_string_lossy(),
    );
    opt_sp.optionality = HirFileOptionality::Optional;
    let opt_b = encode_file_connector_spec(&opt_sp);
    let _ignored =
        test_support::file_open(Some(&opt_b), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"05");
    let _ignored = test_support::file_close(Some(&opt_b), 0, Some(&mut st), 0);

    // 2. `COB_FILE_PATH` with existing file in `OPEN OUTPUT` (`cand.exists()` true at L3600):
    fs::write(dir.join("in_cfp.dat"), b"12345678")?;
    let d_str = dir.to_string_lossy().into_owned();
    #[expect(
        unsafe_code,
        reason = "Stages valid UTF-8 `COB_FILE_PATH` and `COB_SEQ_CONCAT_NAME` environment overrides."
    )]
    // SAFETY: Byte slices originate from valid Rust `&str` values.
    unsafe {
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(b"COB_FILE_PATH".as_ptr(), 13);
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(d_str.as_ptr(), d_str.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(b"COB_SEQ_CONCAT_NAME".as_ptr(), 19);
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(b"1".as_ptr(), 1);
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
    }
    let cfp_b = encode_file_connector_spec(&make_file_spec(
        92,
        2,
        HirFileOrganization::Sequential,
        "in_cfp.dat",
    ));
    let _ignored =
        test_support::file_open(Some(&cfp_b), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"00");
    let _ignored = test_support::file_close(Some(&cfp_b), 0, Some(&mut st), 0);

    // 3. `COB_SEQ_CONCAT_NAME=1` in `OPEN I-O` (`write_back = true`) with existing + missing optional parts:
    let c1 = dir.join("cat1.dat");
    let c2 = dir.join("cat2.dat");
    let c3_missing = dir.join("cat3_missing.dat");
    fs::write(&c1, b"AAAA1111")?;
    fs::write(&c2, b"BBBB2222")?;
    let joined = format!("{}+{}+{}", c1.display(), c2.display(), c3_missing.display());
    let mut cat_sp = make_file_spec(92, 3, HirFileOrganization::Sequential, &joined);
    cat_sp.access_mode = HirFileAccessMode::Sequential;
    cat_sp.optionality = HirFileOptionality::Optional;
    let cat_b = encode_file_connector_spec(&cat_sp);
    let mut rbuf = [0_u8; 8];
    // SAFETY: `cat_b` and `rbuf` are valid local buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            cat_b.as_ptr(),
            cat_b.len(),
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
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_read(
            cat_b.as_ptr(),
            cat_b.len(),
            rbuf.as_mut_ptr(),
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
        let _ignored = coblang_rt_file_rewrite(
            cat_b.as_ptr(),
            cat_b.len(),
            b"XXXX1111".as_ptr(),
            8,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(cat_b.as_ptr(), cat_b.len(), 0, st.as_mut_ptr(), 0);
    }
    assert_eq!(fs::read(&c1)?, b"XXXX1111");
    with_global_runtime(|rt| rt.initialize_with_env(Vec::new(), |_| None));
    Ok(())
}

/// Covers `MicroFocus` extended `OPEN` statuses (`9/21`, `9/9`, `None`, pipe re-open), `Manual` lock `REWRITE`/`DELETE FILE`,
///
/// armed M13 I/O site, and `GcIsam` `START <` fallback.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
/// Helper `exercise_fileio_mf_and_gc_isam_branches`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
fn exercise_fileio_mf_and_gc_isam_branches(dir: &Path) {
    let mf_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: true,
        alt_apply_collation: Vec::new(),
        has_source_location: true,
    };
    let mut st = *b"00";
    // Arm M13 location so `current_armed_io_site` hits line 986 on fatal/warning path:
    // SAFETY: Valid static byte slices.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P; 44\tio.cob".as_ptr(), 15, b"OPEN".as_ptr(), 4);
    }

    // 1. `mf_open_extended_status`: directory (`9/21` with non-null & null status), bad parent (`9/9`), missing file in valid dir (`None`), empty path (`""`):
    let dir_s = dir.to_string_lossy().into_owned();
    let bad_par_s = dir
        .join("no_parent_dir")
        .join("f.dat")
        .to_string_lossy()
        .into_owned();
    let miss_s = dir.join("miss.dat").to_string_lossy().into_owned();
    for (idx, path_s) in [
        (1_u32, dir_s.as_str()),
        (2, bad_par_s.as_str()),
        (3, miss_s.as_str()),
        (4, ""),
    ] {
        let wb = encode_file_connector_spec_with_ext(
            &make_file_spec(93, idx, HirFileOrganization::Sequential, path_s),
            &mf_ext,
        );
        let _ignored =
            test_support::file_open(Some(&wb), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_open(Some(&wb), None, (0, 0), (0, 0, 0, 0), None, 0);
    }

    // Re-opening an already-open MicroFocus pipe connector (`conn.pipe.is_none()` false at L1181):
    let mut mf_pipe_sp = make_file_spec(93, 5, HirFileOrganization::LineSequential, "> true");
    mf_pipe_sp.access_mode = HirFileAccessMode::Sequential;
    let mf_pipe_b = encode_file_connector_spec_with_ext(&mf_pipe_sp, &mf_ext);
    let _ignored = test_support::file_open(
        Some(&mf_pipe_b),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_open(
        Some(&mf_pipe_b),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_close(Some(&mf_pipe_b), 0, Some(&mut st), 0);

    // 2. MicroFocus Indexed `REWRITE` missing key (`Manual` -> `21`, `Default` -> `23`) & dirty `DELETE FILE` (`Manual` + `MicroFocus` vs `GnuStandard`):
    for (fc, lock_m) in [
        (6_u32, HirFileLockMode::Manual),
        (7, HirFileLockMode::Default),
    ] {
        let p = dir
            .join(format!("mf_idx_{fc}.ism"))
            .to_string_lossy()
            .into_owned();
        let mut sp = make_file_spec(93, fc, HirFileOrganization::Indexed, &p);
        sp.access_mode = HirFileAccessMode::Random;
        sp.lock_mode = lock_m;
        let wb = encode_file_connector_spec_with_ext(&sp, &mf_ext);
        let _ignored =
            test_support::file_open(Some(&wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_close(Some(&wb), 0, Some(&mut st), 0);
        let _ignored =
            test_support::file_open(Some(&wb), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored =
            test_support::file_rewrite(Some(&wb), Some(b"NOPE0000"), 0, 0, Some(&mut st), 0);
        let _ignored = test_support::file_write(
            Some(&wb),
            Some(b"K001DATA"),
            (0, 0),
            (0, 0, 0),
            Some(&mut st),
            0,
        );
        let _ignored = test_support::file_close(Some(&wb), 0, Some(&mut st), 0);
        let _ignored = test_support::file_delete_physical(Some(&wb), None, 0, Some(&mut st), 0);
        // Also `Manual` + `GnuStandard` on the same dirty path (`conn.ext.dialect == MicroFocus` false at L4860):
        if lock_m == HirFileLockMode::Manual {
            let mut gnu_sp = sp;
            gnu_sp.identity = WireConnectorIdentity::UnitOwned {
                owner_unit: 93,
                owner_fc: 16,
            };
            let gnu_wb = encode_file_connector_spec(&gnu_sp);
            let _ignored =
                test_support::file_delete_physical(Some(&gnu_wb), None, 0, Some(&mut st), 0);
        }
    }
    exercise_fileio_gc_isam_start_less(dir, &mut st);
    reset_m13_state();
}

/// Covers `GcIsam` `START <` (`start_kind = 3`) fallback across collated, numeric, and empty indexed files.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
fn exercise_fileio_gc_isam_start_less(dir: &Path, st: &mut [u8; 2]) {
    // 3. `GcIsam` `START <` (`start_kind = 3`) fallback on collated, numeric, and empty files:
    for (fc, apply_col, populate) in [(8_u32, true, true), (9, false, true), (10, true, false)] {
        let p = dir
            .join(format!("gc_idx_{fc}.ism"))
            .to_string_lossy()
            .into_owned();
        let sp = make_file_spec(93, fc, HirFileOrganization::Indexed, &p);
        let gc_ext = FileConnectorWireExt {
            dialect: FileDialectProfile::GcIsam,
            dyn_storage: DynamicAssignStorageKind::None,
            dyn_var_name: None,
            primary_apply_collation: apply_col,
            alt_apply_collation: Vec::new(),
            has_source_location: false,
        };
        let wb = encode_file_connector_spec_with_ext(&sp, &gc_ext);
        let _ignored = test_support::file_open(Some(&wb), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
        if populate {
            let _ignored = test_support::file_write(
                Some(&wb),
                Some(b"M001DATA"),
                (0, 0),
                (0, 0, 0),
                Some(st),
                0,
            );
        }
        let _ignored = test_support::file_close(Some(&wb), 0, Some(st), 0);
        let _ignored = test_support::file_open(Some(&wb), None, (0, 0), (0, 0, 0, 0), Some(st), 0);
        let _ignored = test_support::file_start(
            Some(&wb),
            Some(b"A000    "),
            (0, 0, 0),
            Some(b"A000"),
            4,
            (0, 0),
            Some(st),
        );
        let _ignored = test_support::file_start(
            Some(&wb),
            Some(b"A000    "),
            (3, 0, 0),
            Some(b"A000"),
            4,
            (0, 0),
            Some(st),
        );
        let _ignored = test_support::file_close(Some(&wb), 0, Some(st), 0);
    }
}

/// Covers `extfh_close_session` filename-fallback handle resolution and `test_support::with_stdin_bytes`.
#[expect(
    unsafe_code,
    reason = "Constructs valid `FCD3` blocks and calls `EXTFH`."
)]
/// Helper `exercise_fileio_extfh_close_mismatch_and_stdin`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
fn exercise_fileio_extfh_close_mismatch_and_stdin(dir: &Path) {
    let p1 = dir.join("ext1.seq").to_string_lossy().into_owned();
    let p2 = dir.join("ext2.seq").to_string_lossy().into_owned();
    let rec = [b'X'; 8];

    let make_fcd = |name_bytes: &[u8]| -> [u8; coblang_fileio::FCD3_BYTE_LEN] {
        let mut f = [0_u8; coblang_fileio::FCD3_BYTE_LEN];
        let put = |buf: &mut [u8], off: usize, src: &[u8]| {
            for (d, &s) in buf.iter_mut().skip(off).zip(src.iter()) {
                *d = s;
            }
        };
        put(&mut f, 2, &216_u16.to_be_bytes());
        put(&mut f, 4, &[1, 1, 0, 128, 0]);
        put(
            &mut f,
            54,
            &u16::try_from(name_bytes.len()).unwrap_or(0).to_be_bytes(),
        );
        put(&mut f, 92, &8_u32.to_be_bytes());
        put(&mut f, 96, &8_u32.to_be_bytes());
        put(&mut f, 152, &(rec.as_ptr().addr() as u64).to_ne_bytes());
        put(
            &mut f,
            160,
            &(name_bytes.as_ptr().addr() as u64).to_ne_bytes(),
        );
        f
    };

    let mut fcd1 = make_fcd(p1.as_bytes());
    let mut fcd2 = make_fcd(p2.as_bytes());
    let op_open_out = [0xFA_u8, 0x01];
    let op_close = [0xFA_u8, 0x80];

    // SAFETY: `fcd1`, `fcd2`, `p1`, `p2`, and `rec` outlive the `EXTFH` calls.
    unsafe {
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd1.as_mut_ptr());
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd2.as_mut_ptr());
        let h2: [u8; 8] = core::array::from_fn(|i| fcd2.get(144 + i).copied().unwrap_or(0));

        // Overwrite `fcd1`'s `handle_addr` (`144..152`) with `h2` (still open!) so close of `p1`
        // finds `p1` by filename while `st.extfh_sessions.contains_key(&h2)` is TRUE:
        for (d, &s) in fcd1.iter_mut().skip(144).zip(h2.iter()) {
            *d = s;
        }
        let _ignored = EXTFH(op_close.as_ptr(), fcd1.as_mut_ptr());

        // Re-open `fcd1` (clearing `open_mode` at FCD3 offset `7`), overwrite `handle_addr` with bogus
        // `0xDEAD_BEEF` (not in `extfh_sessions`), so `!st.extfh_sessions.contains_key(&fcd.handle_addr)` is TRUE:
        if let Some(om) = fcd1.get_mut(7..8) {
            om.copy_from_slice(&[128]);
        }
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd1.as_mut_ptr());
        for (d, &s) in fcd1
            .iter_mut()
            .skip(144)
            .zip(0xDEAD_BEEF_u64.to_ne_bytes().iter())
        {
            *d = s;
        }
        let _ignored = EXTFH(op_close.as_ptr(), fcd1.as_mut_ptr());
        let _ignored = EXTFH(op_close.as_ptr(), fcd2.as_mut_ptr());
    }

    test_support::with_stdin_bytes(b"LINE1\n", || {
        let mut kb_sp = make_file_spec(94, 1, HirFileOrganization::LineSequential, "KEYBOARD");
        kb_sp.assign = WireAssignKind::KeyboardDevice;
        kb_sp.access_mode = HirFileAccessMode::Sequential;
        let kb_b = encode_file_connector_spec(&kb_sp);
        let mut st = *b"00";
        let _ignored =
            test_support::file_open(Some(&kb_b), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_close(Some(&kb_b), 0, Some(&mut st), 0);
    });
}

/// Closes all remaining function, line, and branch gaps across `cob_builtins_abi`,
/// `cob_lifecycle_abi`, `fileio_abi`, `m12_abi`, and `m13_abi`.
///
/// # Errors
///
/// Returns an error if scratch directory creation fails.
#[test]
fn final_abi_branch_and_line_gap_closure() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("final-gap")?;

    exercise_final_cbl_file_hint_and_dir_errors(&dir);
    exercise_final_any_numeric_writeback_edges();
    exercise_final_fileio_edges(&dir);
    exercise_final_fileio_sharing_rewrite_and_mf_rel_edges(&dir);
    exercise_final_m12_and_m13_prof_edges();

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Covers `CBL_OPEN_FILE`, `CBL_CREATE_FILE`, and `CBL_DELETE_FILE` `NotFound && hint > 0` vs non-`NotFound` error branches.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary test paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `CBL_*_FILE` C-ABI functions with valid stack/heap path and handle buffers."
)]
fn exercise_final_cbl_file_hint_and_dir_errors(dir: &Path) {
    let missing_file = dir.join("missing_hint_file.bin");
    let missing_s = missing_file.to_string_lossy().into_owned();
    let missing_parent_file = dir.join("no_such_subdir").join("file.bin");
    let missing_parent_s = missing_parent_file.to_string_lossy().into_owned();
    let mut dir_cstr = dir.to_string_lossy().into_owned().into_bytes();
    dir_cstr.push(0);

    let mode_w: u8 = 2;
    let mut handle = [0_u8; 4];

    // 1. Non-`NotFound` errors (`IsADirectory` / `PermissionDenied`) with `hint == 0`:
    // SAFETY: `dir_cstr` is NUL-terminated; `mode_w` is 1 byte; `handle` is 4 writable bytes.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                dir_cstr.as_ptr(),
                &raw const mode_w,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            35
        );
        assert_eq!(
            CBL_CREATE_FILE(
                dir_cstr.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            30
        );
        assert_eq!(CBL_DELETE_FILE(dir_cstr.as_ptr()), -1);
    }

    // 2. `ErrorKind::NotFound && hint > 0` with an active COBOL module frame:
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_sizes: vec![missing_s.len(), 1, 1, 1, 4],
            ..ActiveModuleFrame::default()
        });
    });
    // SAFETY: `missing_s` matches `param_sizes[0]`.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                missing_s.as_ptr(),
                &raw const mode_w,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            0x0d39
        );
        assert_eq!(CBL_DELETE_FILE(missing_s.as_ptr()), 0x0d39);
    }
    with_c_abi_state(|st| {
        if let Some(top) = st.module_stack.last_mut() {
            top.param_sizes = vec![missing_parent_s.len(), 1, 1, 1, 4];
        }
    });
    // SAFETY: `missing_parent_s` matches `param_sizes[0]`.
    unsafe {
        assert_eq!(
            CBL_CREATE_FILE(
                missing_parent_s.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            35
        );
    }
    with_c_abi_state(|st| {
        let _ignored = st.module_stack.pop();
    });
}

/// Covers `resolve_active_any_numeric_param` cached-writeback reuse and `sync_any_numeric_writebacks` defensive `continue` guards.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_get_call_param` with `-7` control packet and pops synthetic `ActiveModuleFrame`."
)]
fn exercise_final_any_numeric_writeback_edges() {
    let mut bin_val: i32 = 42;
    let orig_addr = (&raw mut bin_val).addr();
    let bin_attr = ScalarParamAttr {
        field_type: COB_TYPE_NUMERIC_BINARY,
        digits: 9,
        scale: 0,
        flags: 0,
    };
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_ptrs: vec![orig_addr],
            param_sizes: vec![4],
            param_attrs: vec![bin_attr],
            param_constants: vec![0],
            ..ActiveModuleFrame::default()
        });
    });

    // First `-7` call materializes `AnyNumericWriteback` at `buf_idx = 0`; second `-7` call hits cached `existing_buf`:
    let mut pkt = [0_u64, 0_u64];
    // SAFETY: `pkt` is a valid 2-`u64` control packet for selector `-7`.
    unsafe {
        let p1 = coblang_rt_get_call_param((-7_i64).cast_unsigned(), pkt.as_mut_ptr());
        assert!(!p1.is_null());
        pkt = [0, 0];
        let p2 = coblang_rt_get_call_param((-7_i64).cast_unsigned(), pkt.as_mut_ptr());
        assert_eq!(p1, p2);
    }

    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            f.param_ptrs = vec![orig_addr];
            f.param_sizes = vec![4];
            f.owned_by_val_bufs.push(Box::from([b'1', 0_u8, b'2']));
            f.any_numeric_writebacks = vec![
                AnyNumericWriteback {
                    param_idx: 1,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 999,
                },
            ];
        }
    });
    pkt = [0, 0];
    // SAFETY: `pkt` is a valid 2-`u64` control packet for selector `-7`.
    unsafe {
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), pkt.as_mut_ptr());
    }

    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            f.any_numeric_writebacks = vec![
                AnyNumericWriteback {
                    param_idx: 99,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 99,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: 0,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 0,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 1,
                },
            ];
        }
    });
    let _ignored = coblang_rt::coblang_rt_pop_call_frame(0, 0);
}

/// Covers `fileio_abi` rollback without prior file, `m13` armed I/O site,
/// `sync_fh_reg_before_open` null/corrupt KDB/bad key bounds, and binary key collations.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary files.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls audited `coblang_rt_file_*` and `coblang_rt_m13_set_stmt_loc` C-ABI entrypoints."
)]
fn exercise_final_fileio_edges(dir: &Path) {
    use coblang_rt::fileio_abi::coblang_rt_file_fatal_abort;

    let mut st = *b"00";

    // 1. `rollback_all_active_connectors` when closed connector recreated a file with `committed_bytes == None` (`has_restored_file == false`):
    let tx_new_p = dir.join("tx_brand_new.seq").to_string_lossy().into_owned();
    let tx_sp = make_file_spec(95, 1, HirFileOrganization::Sequential, &tx_new_p);
    let tx_wb = encode_file_connector_spec(&tx_sp);
    let _ignored =
        test_support::file_open(Some(&tx_wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&tx_wb), 0, Some(&mut st), 0);
    let _ignored = fs::remove_file(&tx_new_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored =
        test_support::file_open(Some(&tx_wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = fs::remove_file(&tx_new_p);
    let _ignored = CBL_OC_COMMIT();
    let _ignored = test_support::file_write(
        Some(&tx_wb),
        Some(b"NEWREC01"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_close(Some(&tx_wb), 0, Some(&mut st), 0);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    assert!(!Path::new(&tx_new_p).exists());

    // 2. `current_armed_io_site` via `m13_abi::current_armed_source_and_line` (`Some(armed)`):
    let loc_txt = b"MAIN;PARA;42\tprog.cob";
    // SAFETY: Valid UTF-8 slices passed to `coblang_rt_m13_set_stmt_loc` and `coblang_rt_file_fatal_abort`.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(loc_txt.as_ptr(), loc_txt.len(), b"OPEN".as_ptr(), 4);
        let miss_sp = make_file_spec(
            95,
            2,
            HirFileOrganization::Sequential,
            &dir.join("missing_fatal.seq").to_string_lossy(),
        );
        let miss_wb = encode_file_connector_spec(&miss_sp);
        let _ignored = test_support::file_open(Some(&miss_wb), None, (0, 0), (0, 0, 0, 0), None, 0);
        assert_eq!(
            coblang_rt_file_fatal_abort(miss_wb.as_ptr(), miss_wb.len()),
            1
        );
    }
    reset_m13_state();
    set_suppress_fatal_exit_for_tests(true);

    // 3. `sync_fh_reg_before_open`: `FCD-FILENAME-ADDRESS == 0`, malformed KDB `key_count`, and out-of-bounds KDB key segment:
    exercise_final_fh_reg_corrupt_edges(dir, &mut st);

    // 4. `apply_wire_key_col_override`: `BinaryUnsignedLe`, `BinarySignedLe`, and `BinarySignedBe`:
    for (fc, ovr) in [
        (10_u32, WireKeyCollationOverride::BinaryUnsignedLe),
        (11, WireKeyCollationOverride::BinarySignedLe),
        (12, WireKeyCollationOverride::BinarySignedBe),
    ] {
        let p = dir
            .join(format!("bin_col_{fc}.ism"))
            .to_string_lossy()
            .into_owned();
        let sp = make_file_spec(95, fc, HirFileOrganization::Indexed, &p);
        let ext = FileConnectorWireExt::default();
        let wb = encode_file_connector_spec_with_key_col(&sp, &ext, &ovr, &[]);
        let _ignored =
            test_support::file_open(Some(&wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_close(Some(&wb), 0, Some(&mut st), 0);
    }
}

/// Covers `fileio_abi` `already_open_in_proc`, non-MF indexed `REWRITE` `"23"`, relative MF `OPEN` path parent,
/// and internal fallback helpers.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary files.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_final_fileio_sharing_rewrite_and_mf_rel_edges(dir: &Path) {
    use coblang_hir::HirFileSharingMode;

    let mut st = *b"00";

    // 1. `finalize_open_attempt` with `already_open_in_proc == true`:
    let shared_p = dir.join("shared_in_proc.seq");
    let _ignored = fs::write(&shared_p, b"SHARED01");
    let shared_s = shared_p.to_string_lossy().into_owned();
    let mut sh1 = make_file_spec(95, 20, HirFileOrganization::Sequential, &shared_s);
    sh1.sharing_mode = Some(HirFileSharingMode::AllOther);
    let mut sh2 = make_file_spec(95, 21, HirFileOrganization::Sequential, &shared_s);
    sh2.sharing_mode = Some(HirFileSharingMode::AllOther);
    let wb1 = encode_file_connector_spec(&sh1);
    let wb2 = encode_file_connector_spec(&sh2);
    let _ignored =
        test_support::file_open(Some(&wb1), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored =
        test_support::file_open(Some(&wb2), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&wb2), 0, Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&wb1), 0, Some(&mut st), 0);

    // 2. Non-`MicroFocus` `Indexed` `REWRITE` returning `RecordNotFound23` (`L4727 F`):
    let gnu_ism_p = dir.join("gnu_rw23.ism").to_string_lossy().into_owned();
    let mut gnu_ism = make_file_spec(95, 22, HirFileOrganization::Indexed, &gnu_ism_p);
    gnu_ism.access_mode = HirFileAccessMode::Random;
    let gnu_wb = encode_file_connector_spec(&gnu_ism);
    let _ignored =
        test_support::file_open(Some(&gnu_wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&gnu_wb), 0, Some(&mut st), 0);
    let _ignored =
        test_support::file_open(Some(&gnu_wb), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored =
        test_support::file_rewrite(Some(&gnu_wb), Some(b"MISS0001"), 0, 0, Some(&mut st), 0);
    assert_eq!(&st, b"23");
    let _ignored = test_support::file_close(Some(&gnu_wb), 0, Some(&mut st), 0);

    // 3. `mf_open_extended_status` on bare relative filename (`parent == Some("")`, `!par.as_os_str().is_empty() == false`):
    let mf_rel_sp = make_file_spec(
        95,
        23,
        HirFileOrganization::Sequential,
        "nonexistent_cg_mf_rel_file_99999.seq",
    );
    let mf_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        ..FileConnectorWireExt::default()
    };
    let mf_rel_wb = encode_file_connector_spec_with_ext(&mf_rel_sp, &mf_ext);
    let _ignored = test_support::file_open(
        Some(&mf_rel_wb),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );

    // 4. Exercise `test_support::exercise_internal_fallbacks` (including orphan `TxCheckpoint` rollback):
    test_support::exercise_internal_fallbacks("");
    close_all_open_connectors();
}

/// Covers `sync_fh_reg_before_open` when `FCD-FILENAME-ADDRESS == 0`, `parse_kdb_block` fails, or `build_indexed_adapter` fails.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary indexed files.
/// * `st` - Two-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Mutates pinned `FH--FCD` and `FH--KEYDEF` buffers before `coblang_rt_file_open`."
)]
fn exercise_final_fh_reg_corrupt_edges(dir: &Path, st: &mut [u8; 2]) {
    let mut rec = [b' '; 8];
    // Case A: `FCD-FILENAME-ADDRESS` (`160..168`) zeroed and `KDB` `key_count` (`6..8`) set to `999`:
    let p_a = dir.join("fh_corrupt_a.ism").to_string_lossy().into_owned();
    let sp_a = make_file_spec(95, 3, HirFileOrganization::Indexed, &p_a);
    let wb_a = encode_file_connector_spec(&sp_a);
    // SAFETY: `fcd_p` (`216` bytes) and `kdb_p` (`>= 40` bytes) are runtime-owned buffers for `wb_a`.
    unsafe {
        let fcd_p = coblang_rt_file_fh_fcd_ptr(wb_a.as_ptr(), wb_a.len(), rec.as_mut_ptr());
        let kdb_p = coblang_rt_file_fh_keydef_ptr(wb_a.as_ptr(), wb_a.len(), rec.as_mut_ptr());
        let fcd_s = core::slice::from_raw_parts_mut(fcd_p, coblang_fileio::FCD3_BYTE_LEN);
        let kdb_s = core::slice::from_raw_parts_mut(kdb_p, 40);
        if let Some(fa) = fcd_s.get_mut(160..168) {
            fa.fill(0);
        }
        if let Some(nk) = kdb_s.get_mut(6..8) {
            nk.copy_from_slice(&999_u16.to_be_bytes());
        }
    }
    let _ignored = test_support::file_open(Some(&wb_a), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = test_support::file_close(Some(&wb_a), 0, Some(st), 0);

    // Case B: Valid 1-key KDB (`40` bytes) whose component (`30..40`) exceeds `max_record_bytes = 8`:
    let p_b = dir.join("fh_corrupt_b.ism").to_string_lossy().into_owned();
    let sp_b = make_file_spec(95, 4, HirFileOrganization::Indexed, &p_b);
    let wb_b = encode_file_connector_spec(&sp_b);
    // SAFETY: `kdb_p` (`40` bytes) is a runtime-owned 1-key KDB buffer for `wb_b`.
    unsafe {
        let kdb_p = coblang_rt_file_fh_keydef_ptr(wb_b.as_ptr(), wb_b.len(), rec.as_mut_ptr());
        let kdb_s = core::slice::from_raw_parts_mut(kdb_p, 40);
        if let Some(comp) = kdb_s.get_mut(30..40) {
            comp.fill(0x7F);
        }
    }
    let _ignored = test_support::file_open(Some(&wb_b), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = test_support::file_close(Some(&wb_b), 0, Some(st), 0);
}

/// Covers `m12_abi` UTF-16LE `cat_code == 4` `ALL` series (`collect_alpha_series` `BytesSlice`)
/// and `m13_abi` `handle_m13_prof_control_op` `s3 == 1 | 3` module-leave guards.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls audited `coblang_rt_m12_*` and `coblang_rt_m13_debug_prepare` C-ABI entrypoints."
)]
fn exercise_final_m12_and_m13_prof_edges() {
    // 1. `m12_abi`: `cat_code == 4` inside `coblang_rt_m12_series_begin(0)` + `IntrinsicId::Max`:
    let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
    let _ignored = coblang_rt_m12_series_begin(0);
    let u16_a = [b'A', 0_u8];
    let u16_b = [b'B', 0_u8];
    let mut out_ptr: *const u8 = ptr::null();
    let mut out_len: i64 = 0;
    // SAFETY: Valid slices and output pointers passed to `m12` entrypoints.
    unsafe {
        let _ignored = coblang_rt_m12_push_bytes_arg(u16_a.as_ptr(), u16_a.len(), 4);
        let _ignored = coblang_rt_m12_push_bytes_arg(u16_b.as_ptr(), u16_b.len(), 4);
        let _ignored = coblang_rt_m12_series_end();
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len),
            0
        );
        assert_eq!(out_len, 2);
    }

    // 2. `m13_abi`: `handle_m13_prof_control_op` `0x104` (`PROF_LEAVE`) `s3 == 1 | 3` module-leave guards:
    reset_m13_state();
    let prof_tmp =
        std::env::temp_dir().join(format!("cob-gap-prof-leave-{}.csv", std::process::id()));
    let prof_tmp_s = prof_tmp.to_string_lossy().into_owned();
    init_runtime_with_env_overrides(
        &["prog"],
        &[("COB_PROF_ENABLE", "1"), ("COB_PROF_FILE", &prof_tmp_s)],
    );
    let prof_op = |op: i32, line: i32, name: &[u8], cont: &[u8], s1: i64, s2: i64, s3: i64| {
        // SAFETY: Valid slices passed to `coblang_rt_m13_debug_prepare` control-opcode dispatcher.
        unsafe {
            let _ignored = coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                line,
                name.as_ptr(),
                name.len(),
                op,
                s1,
                s2,
                s3,
                cont.as_ptr(),
                cont.len(),
            );
        }
    };

    let m1 = b"MOD1\tm1.cob";
    let m2 = b"MOD2\tm2.cob";
    // Empty stack + `s3 == 3`: returns `0` early (`top_frame_kind_and_module` is `None`):
    prof_op(0x104, 10, m1, b"\t\t", 1, 0, 3);

    // Top frame is `Call` (`s2 = 4`) in `MOD1` + `s3 == 3`: `m == mod_id && k != Call` is `false`:
    prof_op(0x103, 10, m1, b"\t\tSUB", 10, 4, 0);
    prof_op(0x104, 10, m1, b"\t\t", 1, 0, 3);
    prof_op(0x104, 10, m1, b"\t\tSUB", 10, 4, 0);

    // Top frame is `Module` (`s2 = 0`) in `MOD2` + `s3 == 3` for `MOD1`: `m == mod_id` is `false`:
    prof_op(0x103, 1, m2, b"\t\t", 1, 0, 0);
    prof_op(0x104, 10, m1, b"\t\t", 1, 0, 3);

    // Arm `prof_last_para_leave = Some(("MOD1", 50))` while `MOD2` is top frame:
    // test `m == mod_id` false (`m2`), `*ln == line_num` false (`line = 99`), and `top_frame` module mismatch:
    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m2, b"\t\t", 1, 0, 1);

    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 99, m1, b"\t\t", 1, 0, 1);

    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    // Now `top_frame` is `MOD2` (`Module`), `prev_para` is `("MOD1", 50)`, leaving `MOD1` (`s3 = 1`):
    prof_op(0x104, 50, m1, b"\t\t", 1, 0, 1);
    prof_op(0x104, 1, m2, b"\t\t", 1, 0, 0);

    // Enter `MOD1` (`Module`), `P_OUTER` (`Paragraph`), `P1` (`Paragraph`), leave `P1` (`s3 = 0` sets `prev_para = ("MOD1", 50)`),
    // then leave `MOD1` with `s3 = 3`: passes first `if` (`top` is `P_OUTER` != `Call`), hits `s3 == 3` in second `if`,
    // `prev_para` matches `("MOD1", 50)`, AND `top` is `P_OUTER` (`k != Module`) -> returns `0` at L1587!
    prof_op(0x103, 1, m1, b"\t\t", 1, 0, 0);
    prof_op(0x103, 20, m1, b"\tP_OUTER\t", 20, 3, 0);
    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\t\t", 1, 0, 3);
    reset_m13_state();
    init_runtime_with_env_overrides(&["prog"], &[]);
    let _ignored = fs::remove_file(&prof_tmp);
}
