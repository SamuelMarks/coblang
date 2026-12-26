//! Modularized integration tests for `rt_abi_gap_closure_suite`.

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
use std::ffi::{c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicU64, Ordering};

/// Shared helper slice `helpers_ext_1`.
mod helpers_ext_1;
use self::helpers_ext_1::*;
/// Shared helper slice `helpers_ext_2`.
mod helpers_ext_2;
use self::helpers_ext_2::*;
/// Child test slice `gap_fileio_mf_gc_isam_abi`.
mod gap_fileio_mf_gc_isam_abi;
/// Child test slice `gap_posix_and_builtins_abi`.
mod gap_posix_and_builtins_abi;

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

use crate::common_locks::GLOBAL_RT_ABI_LOCK as GAP_LOCK;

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

/// Dummy callback pointer target for `CBL_EXIT_PROC` active self-query test.
const extern "C" fn dummy_exit_cb() -> i32 {
    0
}
