//! Integration tests for `track_10h_abi_suite` (track 10h abi suite).

use core::ptr;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_rt::m10_abi::coblang_rt_disp_flush_env;
use coblang_rt::m12_abi::{
    coblang_rt_m12_begin, coblang_rt_m12_enter_module, coblang_rt_m12_eval_bytes,
    coblang_rt_m12_eval_to_dec, coblang_rt_m12_format_display_dec, coblang_rt_m12_leave_module,
    coblang_rt_m12_pop_dec_arg, coblang_rt_m12_push_bytes_arg, coblang_rt_m12_push_keyword_arg,
    current_module_source_and_id,
};
use coblang_rt::m13_abi::{
    coblang_rt_m13_check_fatal_unhandled, coblang_rt_m13_clear_last_exception,
    coblang_rt_m13_debug_prepare, coblang_rt_m13_debug_set_suppress, coblang_rt_m13_finish_decl,
    coblang_rt_m13_prof_flush, coblang_rt_m13_set_stmt_loc, coblang_rt_m13_set_turn,
    coblang_rt_m13_unhandled_ec, emit_runtime_abort_dump,
};
use coblang_rt::{cob_tidy, coblang_rt_dec_push_ascii, coblang_rt_disp_push_raw};
use coblang_rt_core::exceptions::{
    ExceptionCode, MEMORY_CHECK_CANARY, RuntimeProfiler, RuntimeTraceTracker,
};
use coblang_rt_core::with_global_runtime;

/// Silence `unused_crate_dependencies` across crate dependencies.
use coblang_codegen as _;
use coblang_common as _;
use coblang_diag as _;
use coblang_dynload as _;
use coblang_hir as _;
use coblang_mlir as _;
use coblang_mlir_ffi as _;
use coblang_pp as _;
use coblang_sema as _;
use coblang_syntax as _;

/// Monotonic counter for isolated temporary test directories.
static M13_SEQ: AtomicU64 = AtomicU64::new(1);

/// Serializes tests that mutate process-global `CobolRuntimeContext` state.
static ABI_SUITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquires [`ABI_SUITE_LOCK`] and resets global runtime state via `cob_tidy`.
fn lock_and_reset_rt() -> std::sync::MutexGuard<'static, ()> {
    let guard = ABI_SUITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cob_tidy();
    guard
}

/// Sets an in-process runtime environment variable via `CobolRuntimeContext`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Environment variable value.
fn set_rt_env(key: &str, val: &str) {
    #[expect(
        unsafe_code,
        reason = "Stages valid Rust &str slices into display staging."
    )]
    // SAFETY: `key` and `val` are valid UTF-8 byte slices.
    unsafe {
        let _ignored = coblang_rt_disp_push_raw(key.as_ptr(), key.len());
        let _ignored = coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt_disp_push_raw(val.as_ptr(), val.len());
        let _ignored = coblang_rt_disp_flush_env(1);
    }
}

/// Invokes `coblang_rt_m13_debug_prepare` as a multiplexed `0x1xx` runtime control call.
///
/// # Arguments
///
/// * `op` - Multiplexed `0x1xx` opcode.
/// * `line` - 1-based source line.
/// * `name` - Primary UTF-8 metadata slice.
/// * `s1` - First i64 operand.
/// * `s2` - Second i64 operand.
/// * `s3` - Third i64 operand.
/// * `cont` - Secondary UTF-8 payload slice.
fn call_ctrl(op: i32, line: i32, name: &[u8], s1: i64, s2: i64, s3: i64, cont: &[u8]) -> i32 {
    #[expect(
        unsafe_code,
        reason = "Passes valid stack byte slices into coblang_rt_m13_debug_prepare."
    )]
    // SAFETY: `name` and `cont` are valid live Rust slices; `dbg_ptr` is unused for `op >= 0x100`.
    unsafe {
        coblang_rt_m13_debug_prepare(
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
        )
    }
}

/// Exercises `coblang_rt_m13_set_stmt_loc` and `coblang_rt_m13_debug_prepare` null-pointer guards.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn assert_m13_stmt_loc_and_debug_null_guards() {
    #[expect(
        unsafe_code,
        reason = "Exercises raw C-ABI pointer guards and statement location setter."
    )]
    // SAFETY: Valid slice pointers or explicit null-pointer error probes.
    unsafe {
        let loc_tab = b"MOD1; P1; 14	mod1.cob";
        assert_eq!(
            coblang_rt_m13_set_stmt_loc(loc_tab.as_ptr(), loc_tab.len(), b"MOVE".as_ptr(), 4),
            0
        );
        let loc_empty_sf = b"MOD1; P1; 15	";
        assert_eq!(
            coblang_rt_m13_set_stmt_loc(
                loc_empty_sf.as_ptr(),
                loc_empty_sf.len(),
                b"ADD".as_ptr(),
                3
            ),
            0
        );
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                1,
                ptr::null(),
                2,
                0x100,
                0,
                0,
                0,
                b"A".as_ptr(),
                1
            ),
            -1
        );
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                1,
                b"f.cob".as_ptr(),
                5,
                0x100,
                0,
                0,
                0,
                ptr::null(),
                2
            ),
            -1
        );
    }
}

/// Exercises `0x100`, `0x101`, `0x108`, and unhandled fatal `EC-*` source-file resolution paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_control_ops_and_unhandled_fatal_resolution() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let _ignored = coblang_rt_m13_clear_last_exception();
    assert_m13_stmt_loc_and_debug_null_guards();

    assert_eq!(call_ctrl(0x100, 12, b"s.cob", 0, 0, 0, b"SEC-A"), -2);
    assert_eq!(call_ctrl(0x10F, 1, b"s.cob", 0, 0, 0, b""), 0);

    let zdiv = i64::from(ExceptionCode::EcSizeZeroDivide.to_abi_id());
    assert_eq!(
        call_ctrl(0x101, 5, b"z.cob", zdiv, 0, 0, b"M; P; 5	DIVIDE"),
        0
    );
    assert_eq!(call_ctrl(0x101, 6, b"", zdiv, 0, 0, b"M; P; 6"), 0);
    assert_eq!(call_ctrl(0x101, 7, b"z.cob", -1, 0, 0, b"M; P; 7"), 0);
    assert_eq!(call_ctrl(0x101, 7, b"z.cob", 65000, 0, 0, b"M; P; 7"), 0);

    assert_eq!(
        call_ctrl(
            0x108,
            9,
            b"F1",
            i64::from(b'3'),
            i64::from(b'5'),
            0,
            b"M; P; 9	OPEN"
        ),
        0
    );
    assert_eq!(
        call_ctrl(
            0x108,
            9,
            b"F1",
            i64::from(b'3'),
            i64::from(b'5'),
            0,
            b"M; P; 9"
        ),
        0
    );
    assert_eq!(
        call_ctrl(
            0x108,
            9,
            b"F1",
            i64::from(b'0'),
            i64::from(b'0'),
            0,
            b"M; P; 9"
        ),
        0
    );
    assert_eq!(call_ctrl(0x108, 9, b"F1", -1, 0, 0, b"M; P; 9"), 0);

    let sub_ec = i32::from(ExceptionCode::EcBoundSubscript.to_abi_id());
    assert_eq!(coblang_rt_m13_set_turn(-99, 1), 0);
    assert_eq!(coblang_rt_m13_check_fatal_unhandled(sub_ec, 0), 0);
    assert_eq!(coblang_rt_m13_set_turn(-99, 0), 0);
    assert_eq!(coblang_rt_m13_unhandled_ec(sub_ec), 1);

    cob_tidy();
    while !current_module_source_and_id().0.is_empty() {
        let _ignored = coblang_rt_m12_leave_module();
    }
    assert_eq!(coblang_rt_m13_unhandled_ec(sub_ec), 1);
    #[expect(unsafe_code, reason = "Pushes test module onto M12 stack.")]
    // SAFETY: Valid static byte slices.
    unsafe {
        let _ignored =
            coblang_rt_m12_enter_module(b"M1	CH1".as_ptr(), 6, b"m1_src.cob".as_ptr(), 10);
    }
    assert_eq!(coblang_rt_m13_unhandled_ec(sub_ec), 1);
    let _ignored = coblang_rt_m12_leave_module();
    core::hint::black_box(Ok(()))
}

/// Exercises `DEBUG-ITEM` entry latch, `Gnu` `COB_SET_DEBUG` gate (`0x10`), and null-place formatting (`0x20`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_debug_item_gates_and_null_place() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let mut dbg = [b' '; 132];
    assert_eq!(coblang_rt_m13_debug_set_suppress((28 << 4) | 2), 0);
    assert_eq!(coblang_rt_m13_debug_set_suppress(2), 0);

    set_rt_env("COB_SET_DEBUG", "N");
    #[expect(unsafe_code, reason = "Exercises coblang_rt_m13_debug_prepare gates.")]
    // SAFETY: `dbg` is a 132-byte writable stack array and slice pointers are valid.
    unsafe {
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                10,
                b"X".as_ptr(),
                1,
                0x10,
                0,
                0,
                0,
                b"V".as_ptr(),
                1
            ),
            0
        );
        set_rt_env("COB_SET_DEBUG", "Y");
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                10,
                b"P".as_ptr(),
                1,
                0x10,
                0,
                0,
                0,
                b"START PROGRAM".as_ptr(),
                13
            ),
            0
        );
        assert_eq!(coblang_rt_m13_debug_set_suppress((33 << 4) | 2), 0);
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                10,
                b"P".as_ptr(),
                1,
                0x10,
                0,
                0,
                0,
                b"FALL THROUGH".as_ptr(),
                12
            ),
            1
        );
        let _ignored = coblang_rt_m13_finish_decl(0);
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                11,
                b"BASED-V".as_ptr(),
                7,
                0x20,
                0,
                0,
                0,
                ptr::null(),
                4
            ),
            1
        );
        assert_eq!(&dbg[56..62], b"<NULL>");
        let _ignored = coblang_rt_m13_finish_decl(0);
    }
    assert_eq!(coblang_rt_m13_debug_set_suppress(0), 0);
    core::hint::black_box(Ok(()))
}

/// Exercises `-fdump`, `-fmemory-check` canaries, and `READY TRACE` ABI opcodes (`0x106..=0x10E`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_dump_memory_canaries_and_trace_abi() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let seq = M13_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-m13-dmp-{}-{seq}", std::process::id()));
    let _ignored = fs::create_dir_all(&dir);
    with_global_runtime(|rt| {
        *rt.exceptions_mut().trace_mut() = RuntimeTraceTracker::new();
    });

    emit_runtime_abort_dump("none");
    assert_eq!(call_ctrl(0x109, 3, b"M0	m0.cob", 0, 0, 0, b"	Jan 01"), 0);
    set_rt_env("COB_STACKTRACE", "1");
    set_rt_env("COB_DUMP_FILE", "NONE");
    emit_runtime_abort_dump("disabled-dest");

    let live_val = *b"DATA";
    assert_eq!(
        call_ctrl(0x109, 4, b"M1	m1.cob", 1, 0, 0, b"ENT1	Jan 02"),
        0
    );
    assert_eq!(call_ctrl(0x10A, 8, b"M1	m1.cob", 0, 0, 0, b"P1	MOVE"), 0);
    assert_eq!(call_ctrl(0x10A, 9, b"M1	m1.cob", 0, 0, 0, b"P2	"), 0);
    #[expect(
        unsafe_code,
        reason = "Registers valid stack item and null/group dump items."
    )]
    // SAFETY: `live_val` is a valid 4-byte stack buffer; null/group items do not dereference `ptr`.
    unsafe {
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"GRP".as_ptr(),
            3,
            0x10B,
            1,
            1 | 0x100,
            0,
            live_val.as_ptr(),
            4,
        );
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"FLD".as_ptr(),
            3,
            0x10B,
            1,
            5,
            2,
            live_val.as_ptr(),
            live_val.len(),
        );
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"NUL".as_ptr(),
            3,
            0x10B,
            3,
            1,
            0,
            ptr::null(),
            4,
        );
    }
    set_rt_env("COB_STACKTRACE", "0");
    set_rt_env("COB_DUMP_FILE", "");
    emit_runtime_abort_dump("stderr-dump");
    let dump_file = dir.join("d.txt");
    set_rt_env("COB_STACKTRACE", "1");
    set_rt_env("COB_DUMP_FILE", &dump_file.to_string_lossy());
    emit_runtime_abort_dump("file-dump");
    assert!(dump_file.is_file());
    set_rt_env("COB_DUMP_FILE", &dir.to_string_lossy());
    emit_runtime_abort_dump("dir-fail");
    assert_eq!(call_ctrl(0x10C, 10, b"M1	m1.cob", 0, 0, 0, b""), 0);
    assert_eq!(call_ctrl(0x10C, 10, b"M0	m0.cob", 0, 0, 0, b""), 0);
    set_rt_env("COB_DUMP_FILE", "");
    let _ignored = fs::remove_dir_all(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises `-fmemory-check` canaries (`0x10D..=0x10E`) and `READY TRACE` ABI opcodes (`0x106..=0x107`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_memory_canaries_and_trace_abi() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let seq = M13_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-m13-trc-{}-{seq}", std::process::id()));
    let _ignored = fs::create_dir_all(&dir);
    with_global_runtime(|rt| {
        *rt.exceptions_mut().trace_mut() = RuntimeTraceTracker::new();
    });

    let mut guard = [0_u8; 8];
    #[expect(
        unsafe_code,
        reason = "Exercises 8-byte memory canary init and corruption check."
    )]
    // SAFETY: `guard` is an 8-byte stack buffer cleared via `cob_tidy` before scope exit.
    unsafe {
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                1,
                b"M	V".as_ptr(),
                3,
                0x10D,
                0,
                0,
                0,
                ptr::null(),
                4
            ),
            0
        );
        for _ in 0..2 {
            assert_eq!(
                coblang_rt_m13_debug_prepare(
                    ptr::null_mut(),
                    0,
                    1,
                    b"M	V".as_ptr(),
                    3,
                    0x10D,
                    0,
                    0,
                    0,
                    guard.as_ptr(),
                    guard.len()
                ),
                0
            );
        }
        assert_eq!(guard, MEMORY_CHECK_CANARY);
        assert_eq!(call_ctrl(0x10E, 15, b"m.cob", 0, 0, 0, b""), 0);
        ptr::write_volatile(guard.as_mut_ptr(), 0xFF);
        assert_eq!(call_ctrl(0x10E, 16, b"m.cob", 0, 0, 0, b""), -2);
    }
    cob_tidy();

    set_rt_env("COB_SET_TRACE", "N");
    assert_eq!(call_ctrl(0x106, 1, b"t.cob	TM", 2, 0, 0, b""), 0);
    set_rt_env("COB_SET_TRACE", "Y");
    assert_eq!(call_ctrl(0x106, 1, b"t.cob	TM", 2, 0, 0, b""), 0);
    set_rt_env("COB_TRACE_FILE", "");
    assert_eq!(call_ctrl(0x107, 2, b"t.cob	TM", 0, 0, 0, b"TM"), 0);
    let tr_file = dir.join("trace.log");
    set_rt_env("COB_TRACE_FILE", &tr_file.to_string_lossy());
    assert_eq!(call_ctrl(0x107, 3, b"t.cob	TM", 1, 0, 0, b"SEC1"), 0);
    assert_eq!(call_ctrl(0x107, 4, b"t.cob	TM", 2, 0, 0, b"PAR1"), 0);
    assert_eq!(call_ctrl(0x107, 5, b"t.cob", 3, 0, 0, b"MOVE"), 0);
    set_rt_env("COB_TRACE_FILE", &dir.to_string_lossy());
    assert_eq!(call_ctrl(0x107, 6, b"t.cob	TM", 3, 0, 0, b"ADD"), 0);
    assert_eq!(call_ctrl(0x106, 7, b"t.cob	TM", 0, 0, 0, b""), 0);
    assert_eq!(call_ctrl(0x107, 8, b"t.cob	TM", 3, 0, 0, b"SUB"), 0);
    assert_eq!(call_ctrl(0x106, 9, b"t.cob	TM", 1, 0, 0, b""), 0);
    assert_eq!(call_ctrl(0x106, 10, b"t.cob	TM", 0, 0, 0, b""), 0);

    set_rt_env("COB_DUMP_FILE", "");
    set_rt_env("COB_TRACE_FILE", "");
    let _ignored = fs::remove_dir_all(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises `-fprof` profiler opcodes (`0x102..=0x105`) and `coblang_rt_m13_prof_flush`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_profiler_abi_and_csv_flush() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let seq = M13_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-m13-prf-{}-{seq}", std::process::id()));
    let _ignored = fs::create_dir_all(&dir);
    with_global_runtime(|rt| {
        *rt.exceptions_mut().profiler_mut() = RuntimeProfiler::new();
    });

    set_rt_env("COB_PROF_ENABLE", "0");
    assert_eq!(call_ctrl(0x102, 1, b"PM	p.cob", 1, 0, 0, b"		"), 0);
    assert_eq!(call_ctrl(0x103, 1, b"PM	p.cob", 1, 9, 0, b""), 0);
    assert_eq!(call_ctrl(0x103, 1, b"PM	p.cob", 1, 0, 0, b"		"), 0);
    assert_eq!(call_ctrl(0x104, 1, b"PM	p.cob", 1, 0, 1, b"		"), 0);
    assert_eq!(call_ctrl(0x105, 1, b"PM	p.cob", 0, 0, 0, b""), 0);

    set_rt_env("COB_PROF_ENABLE", "1");
    set_rt_env("COB_PROF_TRACE", "Y");
    set_rt_env("COB_PROF_MAX_DEPTH", "8");
    let csv_explicit = dir.join("out.csv");
    set_rt_env("COB_PROF_FILE", &csv_explicit.to_string_lossy());

    for kind_code in [0_i64, 1, 2, 3, 4] {
        let _ignored = call_ctrl(0x102, 2, b"PM	p.cob", 2, kind_code, 0, b"S1	P1	E1");
    }
    assert_eq!(call_ctrl(0x103, 3, b"PM	p.cob", 3, 9, 0, b""), 0);
    assert_eq!(call_ctrl(0x103, 3, b"PM	p.cob", 3, 3, 1, b"S1	P1	"), 0);
    assert_eq!(call_ctrl(0x103, 4, b"PM	p.cob", 4, 0, 0, b"		"), 0);
    assert_eq!(call_ctrl(0x103, 5, b"PM	p.cob", 5, 2, 0, b"S1		"), 0);
    assert_eq!(call_ctrl(0x103, 6, b"PM	p.cob", 6, 1, 0, b"		E1"), 0);
    assert_eq!(call_ctrl(0x103, 7, b"PM	p.cob", 7, 3, 0, b"S1	P1	"), 0);
    assert_eq!(call_ctrl(0x103, 8, b"PM	p.cob", 8, 4, 0, b"	SUB	"), 0);
    assert_eq!(call_ctrl(0x104, 9, b"PM	p.cob", 4, 0, 1, b"		"), 0);
    assert!(csv_explicit.is_file());

    set_rt_env("COB_PROF_TRACE", "N");
    set_rt_env("COB_PROF_MAX_DEPTH", "1");
    let csv_stem = dir.join("stemprof");
    set_rt_env("COB_PROF_FILE", &csv_stem.to_string_lossy());
    assert_eq!(call_ctrl(0x103, 4, b"PM2	p2.cob", 4, 0, 0, b"		"), 0);
    assert_eq!(call_ctrl(0x103, 5, b"PM2	p2.cob", 5, 3, 0, b"	P2	"), 0);

    with_global_runtime(|rt| *rt.exceptions_mut().profiler_mut() = RuntimeProfiler::new());
    set_rt_env("COB_PROF_MAX_DEPTH", "16");
    set_rt_env("COB_PROF_TRACE", "Y");
    assert_eq!(call_ctrl(0x103, 4, b"PM3	p3.cob", 4, 0, 0, b"		"), 0);
    #[expect(
        unsafe_code,
        reason = "Exercises coblang_rt_m13_prof_flush valid and null-slice paths."
    )]
    // SAFETY: Valid slice and explicit null-slice guard check.
    unsafe {
        assert_eq!(coblang_rt_m13_prof_flush(ptr::null(), 3), -1);
        assert_eq!(coblang_rt_m13_prof_flush(b"pm3".as_ptr(), 3), 0);
    }
    assert!(dir.join("stemprof.csv").is_file());

    set_rt_env("COB_PROF_FILE", "");
    set_rt_env("COB_PROF_TRACE", "N");
    let _ignored = fs::remove_dir_all(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises remaining `m13_abi` debug-gate branches (unset `COB_SET_DEBUG` and `START PROGRAM` mode `0`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_remaining_debug_gate_branches() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    assert_eq!(call_ctrl(0x10A, 1, b"M\tm.cob", 0, 0, 0, b"P\tMOVE"), 0);
    let mut dbg = [b' '; 132];
    #[expect(
        unsafe_code,
        reason = "Tests empty dump_modules 0x10B, short canary, and debug gates."
    )]
    // SAFETY: Stack buffers `dbg` and `short_g` are valid for the passed lengths.
    unsafe {
        let short_g = [0_u8; 4];
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"X".as_ptr(),
            1,
            0x10B,
            1,
            1,
            0,
            short_g.as_ptr(),
            4,
        );
        let _ignored = coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"M\tV".as_ptr(),
            3,
            0x10D,
            0,
            0,
            0,
            short_g.as_ptr(),
            short_g.len(),
        );

        set_rt_env("COB_SET_DEBUG", "");
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                5,
                b"P".as_ptr(),
                1,
                0x10,
                0,
                0,
                0,
                b"START PROGRAM".as_ptr(),
                13
            ),
            0
        );
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                5,
                b"P".as_ptr(),
                1,
                0x00,
                0,
                0,
                0,
                b"START PROGRAM".as_ptr(),
                13
            ),
            1
        );
        let _ignored = coblang_rt_m13_finish_decl(0);
        for (p_arg, l_arg) in [(ptr::null(), 0_usize), (b"OK".as_ptr(), 2)] {
            assert_eq!(
                coblang_rt_m13_debug_prepare(
                    dbg.as_mut_ptr(),
                    dbg.len(),
                    6,
                    b"V".as_ptr(),
                    1,
                    0x20,
                    0,
                    0,
                    0,
                    p_arg,
                    l_arg
                ),
                1
            );
            let _ignored = coblang_rt_m13_finish_decl(0);
        }
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `emit_runtime_abort_dump` stacktrace-only (`any_dump == false`) branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_stacktrace_only_abort_dump_branches() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    assert_eq!(call_ctrl(0x109, 2, b"M0\tm0.cob", 0, 0, 0, b"\tJan 01"), 0);
    set_rt_env("COB_DUMP_FILE", "");
    set_rt_env("COB_STACKTRACE", "1");
    emit_runtime_abort_dump("st-empty");
    assert_eq!(call_ctrl(0x10A, 3, b"M0\tm0.cob", 0, 0, 0, b"P0\tMOVE"), 0);
    set_rt_env("COB_STACKTRACE", "0");
    emit_runtime_abort_dump("st-off");
    set_rt_env("COB_STACKTRACE", "1");
    emit_runtime_abort_dump("st-on");
    let _ignored = call_ctrl(0x10C, 4, b"M0\tm0.cob", 0, 0, 0, b"");
    core::hint::black_box(Ok(()))
}

/// Exercises remaining `-fprof` edge paths (un-armed `s3==1`, empty-stack `0x104`, `COB_PROF_TRACE=N`, unwritable CSV, and default stem).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m13_remaining_profiler_edge_branches() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let seq = M13_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-m13-pe-{}-{seq}", std::process::id()));
    let _ignored = fs::create_dir_all(&dir);

    with_global_runtime(|rt| *rt.exceptions_mut().profiler_mut() = RuntimeProfiler::new());
    set_rt_env("COB_PROF_ENABLE", "1");
    set_rt_env("COB_PROF_TRACE", "N");
    set_rt_env("COB_PROF_MAX_DEPTH", "16");
    assert_eq!(call_ctrl(0x104, 1, b"PM\tp.cob", 1, 0, 0, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x105, 1, b"PM\tp.cob", 0, 0, 0, b""), 0);
    assert_eq!(call_ctrl(0x103, 2, b"PM\tp.cob", 2, 0, 1, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x103, 3, b"PM\tp.cob", 3, 2, 0, b"S1\t\t"), 0);
    assert_eq!(call_ctrl(0x104, 4, b"PM\tp.cob", 3, 2, 1, b"S1\t\t"), 0);
    set_rt_env("COB_PROF_FILE", &dir.to_string_lossy());
    assert_eq!(call_ctrl(0x105, 5, b"PM\tp.cob", 0, 0, 0, b""), 0);
    set_rt_env("COB_PROF_FILE", "");
    assert_eq!(call_ctrl(0x103, 2, b"PMD\tp.cob", 2, 0, 0, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x104, 2, b"PMD\tp.cob", 2, 0, 1, b"\t\t"), 0);
    if let Some(arg0) = std::env::args().next()
        && let Some(stem) = std::path::Path::new(&arg0)
            .file_stem()
            .and_then(|s| s.to_str())
    {
        let _ignored = fs::remove_file(format!("{stem}.csv"));
    }
    let _ignored = fs::remove_dir_all(&dir);
    core::hint::black_box(Ok(()))
}

/// Pushes a UTF-8 keyword into the active `M12` intrinsic frame.
///
/// # Arguments
///
/// * `kw` - Keyword string.
fn m12_kw(kw: &str) {
    #[expect(
        unsafe_code,
        reason = "Passes valid Rust &str bytes to coblang_rt_m12_push_keyword_arg."
    )]
    // SAFETY: `kw` is a live UTF-8 string slice.
    unsafe {
        let _ignored = coblang_rt_m12_push_keyword_arg(kw.as_ptr(), kw.len());
    }
}

/// Pushes a byte argument with `cat` into the active `M12` intrinsic frame.
///
/// # Arguments
///
/// * `bytes` - Argument bytes.
/// * `cat` - Category code (`0=Alpha`, `1=NatUtf16`, `2=Utf8`, `4=NatUtf16Le`).
fn m12_bytes(bytes: &[u8], cat: i32) {
    #[expect(
        unsafe_code,
        reason = "Passes valid Rust byte slice to coblang_rt_m12_push_bytes_arg."
    )]
    // SAFETY: `bytes` is a live Rust slice.
    unsafe {
        let _ignored = coblang_rt_m12_push_bytes_arg(bytes.as_ptr(), bytes.len(), cat);
    }
}

/// Evaluates the active `M12` bytes frame into a `Vec<u8>`.
fn m12_finish_bytes() -> Vec<u8> {
    let mut p: *const u8 = ptr::null();
    let mut l: i64 = 0;
    #[expect(
        unsafe_code,
        reason = "Evaluates M12 bytes frame into stack out-pointers."
    )]
    // SAFETY: `p` and `l` are valid writable stack slots; returned slice is pinned in arena.
    unsafe {
        let _ignored = coblang_rt_m12_eval_bytes(&raw mut p, &raw mut l);
        let n = usize::try_from(l).unwrap_or(0);
        if p.is_null() || n == 0 {
            Vec::new()
        } else {
            core::slice::from_raw_parts(p, n).to_vec()
        }
    }
}

/// Exercises `m12_abi` UTF-16LE swapping, `TRIM`, `SUBSTITUTE`, `HEX-OF` EBCDIC, `CONVERT`, `MODULE-ID`, and `ISO2023` modes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_abi_unicode_convert_substitute_and_iso_modes() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    #[expect(
        unsafe_code,
        reason = "Tests nested module registration with empty tab segment and dec push."
    )]
    // SAFETY: Valid byte slices.
    unsafe {
        let _ignored =
            coblang_rt_m12_enter_module(b"ROOT\t\tCHILD".as_ptr(), 11, b"r.cob".as_ptr(), 5);
    }
    for mode_kw in [
        "NESTED",
        "ACTIVATING",
        "TOP-LEVEL",
        "STACK",
        "CURRENT",
        "BOGUS",
    ] {
        let _ignored = coblang_rt_m12_begin(106, 0);
        m12_kw(mode_kw);
        let _ignored = m12_finish_bytes();
    }
    let _ignored = coblang_rt_m12_leave_module();

    // UTF-16LE push (even & odd lengths) + __DISPLAY_NAT_LE__ output swap + __NAT_EBCDIC__ HEX-OF.
    let _ignored = coblang_rt_m12_begin(93, 0);
    m12_bytes(&[b'A', 0x00, b'B', 0x00], 4);
    m12_bytes(&[b'C', 0x00, 0x7F], 4);
    let _ignored = m12_finish_bytes();

    let _ignored = coblang_rt_m12_begin(94, 0);
    m12_bytes(b"AB", 0);
    m12_kw("__DISPLAY_NAT_LE__");
    assert_eq!(m12_finish_bytes(), vec![b'A', 0x00, b'B', 0x00]);

    let _ignored = coblang_rt_m12_begin(86, 0);
    m12_bytes(&[0x00, b'A', 0x00, b'1'], 1);
    m12_kw("__NAT_EBCDIC__");
    assert_eq!(m12_finish_bytes(), b"C1F1");

    // TRIM with 1-byte Bytes, 1-digit Decimal, and 2-digit Decimal pad char.
    for pad_num in ["5", "12"] {
        let _ignored = coblang_rt_m12_begin(71, 0);
        m12_bytes(b"55ABC55", 0);
        #[expect(unsafe_code, reason = "Pushes valid ASCII decimal literal.")]
        // SAFETY: `pad_num` is a valid ASCII slice.
        unsafe {
            let _ignored = coblang_rt_dec_push_ascii(pad_num.as_ptr(), pad_num.len());
        }
        let _ignored = coblang_rt_m12_pop_dec_arg();
        let _ignored = m12_finish_bytes();
    }
    let _ignored = coblang_rt_m12_begin(71, 0);
    m12_bytes(b"XXABCXX", 0);
    m12_bytes(b"X", 0);
    assert_eq!(m12_finish_bytes(), b"ABC");

    // SUBSTITUTE with ANYCASE, FIRST, LAST, unknown keyword, and trailing unpaired token.
    for kw in ["ANYCASE", "FIRST", "LAST", "OTHER"] {
        let _ignored = coblang_rt_m12_begin(72, 0);
        m12_bytes(b"Hello World", 0);
        m12_kw(kw);
        m12_bytes(b"hello", 0);
        m12_bytes(b"Hi", 0);
        m12_bytes(b"unpaired", 0);
        let _ignored = m12_finish_bytes();
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `m12_abi` `CONVERT` format combinations, `ISO2023` error fallbacks, and `mode=2` `format_display_dec`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_abi_convert_iso_fallbacks_and_display_dec_modes() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    for (src, cat, k1, k2, extra) in [
        (&b"41"[..], 0, "HEX", "BIT", ""),
        (&[0x00, b'A'][..], 1, "NATIONAL", "HEX", ""),
        (&[0x00, b'A'][..], 1, "NATIONAL", "HEX", "__NAT_EBCDIC__"),
        (&b"AB"[..], 0, "ALPHANUMERIC", "NATIONAL", ""),
        (&[0x00, b'A'][..], 1, "NATIONAL", "ALPHANUMERIC", ""),
    ] {
        let _ignored = coblang_rt_m12_begin(88, 0);
        m12_bytes(src, cat);
        m12_kw(k1);
        m12_kw(k2);
        if !extra.is_empty() {
            m12_kw(extra);
        }
        let _ignored = m12_finish_bytes();
    }

    // ISO2023 FormattedTime, FormattedDatetime, ExceptionStatement, ExceptionStatus, and Sqrt(-1) + Sin(" 0 ").
    for code in [53_i32, 52, 114, 115] {
        let _ignored = coblang_rt_m12_begin(code, 0);
        m12_kw("__ISO2023__");
        let _ignored = m12_finish_bytes();
    }

    let _ignored = coblang_rt_m12_begin(23, 0);
    #[expect(unsafe_code, reason = "Pushes valid ASCII decimal literal.")]
    // SAFETY: Static ASCII slice.
    unsafe {
        let _ignored = coblang_rt_dec_push_ascii(b"-1".as_ptr(), 2);
    }
    let _ignored = coblang_rt_m12_pop_dec_arg();
    m12_kw("__ISO2023__");
    assert_eq!(coblang_rt_m12_eval_to_dec(), 1);

    let _ignored = coblang_rt_m12_begin(21, 0);
    m12_bytes(b"0", 0);
    assert_eq!(coblang_rt_m12_eval_to_dec(), 0);

    // coblang_rt_m12_format_display_dec mode=2 (Numval=75 vs Sin=21, period vs comma).
    let mut p: *const u8 = ptr::null();
    let mut l: i64 = 0;
    for (code, comma) in [(75_i32, 0), (21_i32, 1)] {
        #[expect(
            unsafe_code,
            reason = "Pushes valid ASCII decimal and formats with mode=2."
        )]
        // SAFETY: Valid slice and writable stack pointers `p`, `l`.
        unsafe {
            let _ignored = coblang_rt_dec_push_ascii(b"12.50".as_ptr(), 5);
            assert_eq!(
                coblang_rt_m12_format_display_dec(2, code, 0, 0, 1, comma, &raw mut p, &raw mut l),
                0
            );
        }
    }
    core::hint::black_box(Ok(()))
}

/// Exercises final `m12_abi` (`TRIM` args, `CONVERT` `ANY`/error/formats, `__M12_FULL__`) and `m13_abi` (`None` env & `.csv` dir) branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_and_m13_final_edge_branches() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    let seq = M13_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-m13-fin-{}-{seq}", std::process::id()));
    let bad_csv_dir = dir.join("unwritable.csv");
    let _ignored = fs::create_dir_all(&bad_csv_dir);
    with_global_runtime(|rt| *rt = coblang_rt_core::CobolRuntimeContext::new());

    // Unset COB_SET_DEBUG (`lookup_env == None`) with 0x10 and 0x00, plus unset COB_DUMP_FILE stacktrace-only abort.
    let mut dbg = [b' '; 132];
    #[expect(
        unsafe_code,
        reason = "Tests coblang_rt_m13_debug_prepare with fresh unset runtime env."
    )]
    // SAFETY: `dbg` is a writable 132-byte stack buffer.
    unsafe {
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                1,
                b"P".as_ptr(),
                1,
                0x10,
                0,
                0,
                0,
                b"V".as_ptr(),
                1
            ),
            0
        );
        assert_eq!(
            coblang_rt_m13_debug_prepare(
                dbg.as_mut_ptr(),
                dbg.len(),
                1,
                b"P".as_ptr(),
                1,
                0x00,
                0,
                0,
                0,
                b"V".as_ptr(),
                1
            ),
            1
        );
        let _ignored = coblang_rt_m13_finish_decl(0);
    }
    assert_eq!(call_ctrl(0x109, 2, b"M0\tm0.cob", 0, 0, 0, b"\tJan 01"), 0);
    assert_eq!(call_ctrl(0x10A, 3, b"M0\tm0.cob", 0, 0, 0, b"P0\tMOVE"), 0);
    emit_runtime_abort_dump("unset-dump-env-st");
    let _ignored = call_ctrl(0x10C, 4, b"M0\tm0.cob", 0, 0, 0, b"");
    assert_eq!(call_ctrl(0x109, 2, b"M1\tm1.cob", 1, 0, 0, b"\tJan 01"), 0);
    set_rt_env("COB_DUMP_FILE", "NONE");
    emit_runtime_abort_dump("dump-enabled-but-none");
    let _ignored = call_ctrl(0x10C, 4, b"M1\tm1.cob", 0, 0, 0, b"");

    // Profiler: COB_PROF_ENABLE=0 prof_flush, 0x105 with active frame & COB_PROF_TRACE=N/Y, 0x104 when aborted_on_overflow (can_emit_csv==false), and .csv dir write fail.
    set_rt_env("COB_PROF_ENABLE", "0");
    #[expect(
        unsafe_code,
        reason = "Tests prof_flush when profiler env is disabled."
    )]
    // SAFETY: Static 2-byte slice.
    unsafe {
        assert_eq!(coblang_rt_m13_prof_flush(b"pm".as_ptr(), 2), 0);
    }
    with_global_runtime(|rt| *rt.exceptions_mut().profiler_mut() = RuntimeProfiler::new());
    set_rt_env("COB_PROF_ENABLE", "1");
    assert_eq!(call_ctrl(0x104, 1, b"PM\tp.cob", 1, 0, 1, b"\t\t"), 0);
    set_rt_env("COB_PROF_TRACE", "N");
    set_rt_env("COB_PROF_MAX_DEPTH", "1");
    assert_eq!(call_ctrl(0x103, 2, b"PM\tp.cob", 2, 0, 0, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x103, 3, b"PM\tp.cob", 3, 3, 0, b"\tP1\t"), 0);
    assert_eq!(call_ctrl(0x104, 4, b"PM\tp.cob", 2, 0, 1, b"\t\t"), 0);
    with_global_runtime(|rt| *rt.exceptions_mut().profiler_mut() = RuntimeProfiler::new());
    set_rt_env("COB_PROF_MAX_DEPTH", "16");
    set_rt_env("COB_PROF_FILE", &bad_csv_dir.to_string_lossy());
    assert_eq!(call_ctrl(0x103, 2, b"PM\tp.cob", 10, 0, 0, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x103, 3, b"PM\tp.cob", 20, 3, 0, b"\tP1\t"), 0);
    assert_eq!(call_ctrl(0x104, 4, b"PM\tp.cob", 20, 3, 1, b"\tP1\t"), 0);
    assert_eq!(call_ctrl(0x104, 5, b"PM\tp.cob", 10, 0, 1, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x103, 2, b"PM\tp.cob", 10, 0, 0, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x105, 6, b"PM\tp.cob", 0, 0, 0, b""), 0);
    set_rt_env("COB_PROF_TRACE", "Y");
    assert_eq!(call_ctrl(0x103, 2, b"PM\tp.cob", 2, 0, 0, b"\t\t"), 0);
    assert_eq!(call_ctrl(0x105, 3, b"PM\tp.cob", 0, 0, 0, b""), 0);
    let _ignored = fs::remove_dir_all(&dir);
    core::hint::black_box(Ok(()))
}

/// Exercises final `m12_abi` branches (`__M12_FULL__`, `TRIM` extras, and `CONVERT` `ANY`/error/format pairs).
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_final_trim_and_convert_edge_branches() -> coblang_common::Result<()> {
    let _rt_guard = lock_and_reset_rt();
    // M12: __M12_FULL__, TRIM with BOTH + empty/2-byte/1-byte/dec/keyword extras, CONVERT ANY/BOGUS/invalid-hex/format pairs.
    let _ignored = coblang_rt_m12_begin(71, 0);
    m12_bytes(b"5XABCX5", 0);
    m12_kw("BOTH");
    m12_kw("__M12_FULL__");
    m12_bytes(b"", 0);
    m12_bytes(b"X", 0);
    #[expect(unsafe_code, reason = "Pushes 1-digit and 2-digit decimals to TRIM.")]
    // SAFETY: Valid static ASCII slices.
    unsafe {
        let _ignored = coblang_rt_dec_push_ascii(b"5".as_ptr(), 1);
        let _ignored = coblang_rt_m12_pop_dec_arg();
        let _ignored = coblang_rt_dec_push_ascii(b"12".as_ptr(), 2);
        let _ignored = coblang_rt_m12_pop_dec_arg();
    }
    m12_kw("EXTRAKW");
    let _ignored = m12_finish_bytes();

    let _ignored = coblang_rt_m12_begin(71, 0);
    m12_bytes(b"ABC", 0);
    m12_kw("BOTH");
    m12_bytes(b"XY", 0);
    let _ignored = m12_finish_bytes();

    for kws in [
        &["ANY", "ANUM", "HEX"][..],
        &["BOGUS", "ANUM", "HEX"][..],
        &["HEX", "BIT"][..],
        &["NATIONAL", "HEX"][..],
        &["HEX", "ANUM"][..],
        &["BIT", "BASE64"][..],
        &["BASE64", "HEX"][..],
    ] {
        let _ignored = coblang_rt_m12_begin(88, 0);
        m12_bytes(b"ZZ", 0);
        for &k in kws {
            m12_kw(k);
        }
        let _ignored = m12_finish_bytes();
    }
    core::hint::black_box(Ok(()))
}
