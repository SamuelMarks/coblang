//! Cohesive `ec_and_debug_abi` submodule for `m13_abi`.

use super::dump_and_prof_abi::{
    handle_m13_dump_frame_op, handle_m13_dump_item_reg, handle_m13_mem_canary_check,
    handle_m13_mem_canary_init, handle_m13_prof_control_op, handle_m13_prof_flush_all,
};

use super::dump_and_prof_abi_part2::handle_m13_trace_control_op;

use super::{
    IoTurnState, M13ProcessState, M13RtControlRequest, STMT_LOC_ARMED, emit_runtime_abort_dump,
};

use crate::{read_raw_slice, write_raw_slice};

use coblang_rt_core::exceptions::{
    DeclarativeGuardState, ExceptionCode, ExceptionLevel, ExceptionRecord, ExceptionSeverity,
    ProgramDebugMode, ResumeTarget, TurnCheckingMode, parse_cob_set_debug,
};

use coblang_rt_core::with_global_runtime;

use std::io::Write as _;

use std::sync::atomic::Ordering as AtomicOrdering;

use std::sync::{Mutex, MutexGuard, OnceLock};

/// Returns the singleton [`M13ProcessState`] mutex.
pub(super) fn global_m13_state() -> &'static Mutex<M13ProcessState> {
    /// Singleton M13 pending-exception and recursive-frame mutex.
    static STATE: OnceLock<Mutex<M13ProcessState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(M13ProcessState::default()))
}

/// Locks [`global_m13_state`], recovering cleanly if poisoned.
pub(super) fn lock_m13() -> MutexGuard<'static, M13ProcessState> {
    global_m13_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Resets transient M13 process state on `cob_tidy` / test boundaries.
pub fn reset_m13_state() {
    let mut st = lock_m13();
    st.pending_stmt_ec = None;
    st.armed_stmt_location.clear();
    st.armed_source_file.clear();
    st.armed_stmt_verb.clear();
    STMT_LOC_ARMED.store(false, AtomicOrdering::Relaxed);
    st.debug_entry_mode = 0;
    st.debug_goto_line = 0;
    st.cobol2023_nonfatal_bounds = false;
    st.gnu_debug_numeric_check = false;
    st.recursive_frames.clear();
    st.dump_modules.clear();
    st.memory_canaries.clear();
    st.prof_default_stem.clear();
    st.prof_default_src.clear();
    st.prof_last_para_leave = None;
}

/// Flushes any accumulated `-fprof` CSV profiling data once at run-unit termination (`cob_tidy` / `STOP RUN`).
pub fn flush_prof_on_run_unit_exit() {
    let has_data = with_global_runtime(|rt| rt.exceptions().profiler().can_emit_csv());
    if !has_data {
        return;
    }
    let (stem, src) = {
        let m13 = lock_m13();
        let s = if m13.prof_default_stem.is_empty() {
            String::from("prof")
        } else {
            m13.prof_default_stem.clone()
        };
        let f = if m13.prof_default_src.is_empty() {
            s.clone()
        } else {
            m13.prof_default_src.clone()
        };
        (s, f)
    };
    let _ignored = handle_m13_prof_flush_all(&stem, &src);
}

/// Arms the current statement's ISO location and verb name before evaluating an `ON SIZE ERROR` statement.
///
/// # Arguments
///
/// * `loc_ptr` - UTF-8 ISO location bytes (`"<unit>; <proc>; <line>"` or `"<iso>\t<src_file>"`).
/// * `loc_len` - Byte length of `loc_ptr`.
/// * `stmt_ptr` - UTF-8 verb bytes.
/// * `stmt_len` - Byte length of `stmt_ptr`.
///
/// # Safety
///
/// Non-zero `(loc_ptr, loc_len)` and `(stmt_ptr, stmt_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room statement location arming C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_set_stmt_loc(
    loc_ptr: *const u8,
    loc_len: usize,
    stmt_ptr: *const u8,
    stmt_len: usize,
) -> i32 {
    if loc_len == 0 && stmt_len == 0 {
        if STMT_LOC_ARMED.load(AtomicOrdering::Relaxed) {
            {
                let mut m13 = lock_m13();
                m13.armed_stmt_location.clear();
                m13.armed_stmt_verb.clear();
            }
            STMT_LOC_ARMED.store(false, AtomicOrdering::Relaxed);
        }
        return 0;
    }
    // SAFETY: Forwarded from caller preconditions.
    let loc_s = unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_m13_set_stmt_loc", "loc") }
        .map_or_else(
            |_| String::new(),
            |b| String::from_utf8_lossy(b).into_owned(),
        );
    // SAFETY: Forwarded from caller preconditions.
    let stmt_s =
        unsafe { read_raw_slice(stmt_ptr, stmt_len, "coblang_rt_m13_set_stmt_loc", "stmt") }
            .map_or_else(
                |_| String::new(),
                |b| String::from_utf8_lossy(b).into_owned(),
            );
    let mut parts = loc_s.split('\t');
    let iso_loc = parts.next().unwrap_or("").to_owned();
    let src_file_opt = parts.next();
    let is_nonempty = !iso_loc.is_empty() || !stmt_s.is_empty();
    let mut m13 = lock_m13();
    m13.armed_stmt_location = iso_loc;
    if let Some(sf) = src_file_opt
        && !sf.is_empty()
    {
        sf.clone_into(&mut m13.armed_source_file);
    }
    m13.armed_stmt_verb = stmt_s;
    STMT_LOC_ARMED.store(is_nonempty, AtomicOrdering::Relaxed);
    let sig_loc = m13
        .armed_stmt_location
        .rsplit_once(';')
        .map(|(_, r)| r.trim())
        .filter(|ln| !ln.is_empty() && !m13.armed_source_file.is_empty())
        .map(|ln| format!("{}:{ln}", m13.armed_source_file));
    drop(m13);
    if let Some(loc) = sig_loc {
        crate::cob_lifecycle_abi::record_signal_stmt_location(&loc);
    }
    0
}

/// Returns the active `"<source_file>:<line>"` armed via [`coblang_rt_m13_set_stmt_loc`], if any.
#[must_use]
pub fn current_armed_source_and_line() -> Option<String> {
    let (src_owned, line_part_owned) = {
        let m13 = lock_m13();
        (
            m13.armed_source_file.trim().to_owned(),
            m13.armed_stmt_location
                .rsplit(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_owned(),
        )
    };
    if !src_owned.is_empty()
        && let Ok(line_no) = line_part_owned.parse::<u32>()
        && line_no > 0
    {
        Some(format!("{src_owned}:{line_no}"))
    } else {
        None
    }
}

/// Records `code` into `LAST EXCEPTION` (with `statement` and `location`), and if `mark_pending_when_enabled`
/// holds and `rt.exceptions().is_enabled(code)` is `true`, latches `pending_stmt_ec` for `CheckException`.
///
/// # Arguments
///
/// * `code` - Raised [`ExceptionCode`].
/// * `statement` - Originating COBOL verb name (e.g. `"DIVIDE"`, `"MOVE"`).
/// * `location` - Formatted ISO location `"<unit>; <proc>; <line>"` (`""` falls back to `armed_stmt_location`).
/// * `mark_pending_when_enabled` - Whether enabled checking should trigger `DECLARATIVES` / fatal check at statement end.
pub fn note_runtime_exception(
    code: ExceptionCode,
    statement: &str,
    location: &str,
    mark_pending_when_enabled: bool,
) {
    let (armed_loc, armed_verb) = {
        let m13 = lock_m13();
        (m13.armed_stmt_location.clone(), m13.armed_stmt_verb.clone())
    };
    let enabled = with_global_runtime(|rt| {
        let eff_loc = if !location.is_empty() {
            location.to_owned()
        } else if !armed_loc.is_empty() {
            armed_loc
        } else {
            rt.exceptions().exception_location().to_owned()
        };
        let eff_stmt = if !statement.is_empty() {
            statement.to_owned()
        } else if !armed_verb.is_empty() {
            armed_verb
        } else {
            rt.exceptions()
                .last_record()
                .map_or("", |r| r.statement.as_str())
                .to_owned()
        };
        rt.exceptions_mut().raise(ExceptionRecord {
            code,
            statement: eff_stmt,
            location: eff_loc,
            file_name: String::new(),
        });
        rt.exceptions().is_enabled(code)
    });

    if mark_pending_when_enabled && enabled {
        let mut m13 = lock_m13();
        if m13.pending_stmt_ec.is_none() {
            m13.pending_stmt_ec = Some(code);
        }
    }
}

/// Records a non-`"00"` COBOL `FILE STATUS` into [`coblang_rt_core::exceptions::ExceptionRuntimeState`].
///
/// Updates `FUNCTION EXCEPTION-FILE`, `EXCEPTION-LOCATION`, `EXCEPTION-STATEMENT`, and `EXCEPTION-STATUS`
/// to reflect the I/O condition, and arms `pending_stmt_ec` when `>>TURN` checking is enabled for it.
///
/// # Arguments
///
/// * `io_status` - Two-byte ASCII `FILE STATUS` (e.g. `*b"35"`).
/// * `file_name` - COBOL file connector name (e.g. `"TEST-FILE"`).
pub fn note_io_exception(io_status: [u8; 2], file_name: &str) {
    record_io_exception_status(io_status, file_name, true);
}

/// Records a non-`"00"` COBOL `FILE STATUS` into [`coblang_rt_core::exceptions::ExceptionRuntimeState`],
/// optionally arming `pending_stmt_ec` when `allow_pending` and `>>TURN` checking are both enabled.
///
/// # Arguments
///
/// * `io_status` - Two-byte ASCII `FILE STATUS` (e.g. `*b"35"`).
/// * `file_name` - COBOL file connector name (e.g. `"TEST-FILE"`).
/// * `allow_pending` - Whether `pending_stmt_ec` may be armed for post-statement exception dispatch.
pub fn record_io_exception_status(io_status: [u8; 2], file_name: &str, allow_pending: bool) {
    let Some(code) = ExceptionCode::from_io_status_bytes(io_status) else {
        return;
    };
    let (armed_loc, armed_verb, io_explicit, file_ovr) = {
        let m13 = lock_m13();
        let fkey = file_name.trim().to_ascii_uppercase();
        (
            m13.armed_stmt_location.clone(),
            m13.armed_stmt_verb.clone(),
            m13.io_turn_state == IoTurnState::ExplicitOverride,
            m13.io_turn_file_overrides.get(&fkey).copied(),
        )
    };
    let enabled = with_global_runtime(|rt| {
        let is_en = file_ovr.unwrap_or_else(|| rt.exceptions().is_enabled(code));
        if !io_explicit || is_en {
            rt.exceptions_mut().raise_io_verbatim(
                io_status,
                ExceptionRecord {
                    code,
                    statement: armed_verb,
                    location: armed_loc,
                    file_name: String::from(file_name),
                },
            );
        }
        is_en
    });
    if allow_pending && enabled {
        let mut m13 = lock_m13();
        if m13.pending_stmt_ec.is_none() {
            m13.pending_stmt_ec = Some(code);
        }
    }
}

/// Returns `true` when `GnuCOBOL` `-debug` / `-fec=data` fatal numeric `MOVE` checking is active (`0030`).
#[must_use]
pub fn is_gnu_debug_numeric_check_enabled() -> bool {
    lock_m13().gnu_debug_numeric_check
}

/// Stages or clears a `\t`-separated list of uppercase COBOL file names for subsequent
/// `coblang_rt_m13_set_turn` file-scoped `>>TURN EC-I-O <file...>` calls (`run_file/0138`).
///
/// # Arguments
///
/// * `raw_tab_separated` - `Some("F1\tF2")` to stage file names, or `None` to clear.
pub fn stage_turn_file_scope(raw_tab_separated: Option<&str>) {
    let mut m13 = lock_m13();
    m13.staged_turn_files.clear();
    if let Some(raw) = raw_tab_separated {
        for part in raw.split('\t') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                m13.staged_turn_files.push(trimmed.to_ascii_uppercase());
            }
        }
    }
}

/// Applies `>>TURN selector CHECKING {ON [WITH LOCATION] | OFF}` at runtime.
///
/// # Arguments
///
/// * `ec_abi_id` - `ExceptionCode::to_abi_id()` (`<= 0` selects `EC-ALL`).
/// * `mode_code` - `0` = `Disabled`, `1` = `Enabled`, `2` = `EnabledWithLocation`.
#[expect(unsafe_code, reason = "Audited clean-room `>>TURN` C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_set_turn(ec_abi_id: i32, mode_code: i32) -> i32 {
    if ec_abi_id == -99 {
        lock_m13().cobol2023_nonfatal_bounds = mode_code != 0;
        return 0;
    }
    if ec_abi_id == -98 {
        with_global_runtime(|rt| rt.decimal_stack_mut().set_fast_compare(mode_code != 0));
        return 0;
    }
    if ec_abi_id == -97 {
        lock_m13().gnu_debug_numeric_check = mode_code != 0;
        return 0;
    }
    let selector = if ec_abi_id <= 0 {
        ExceptionCode::EcAll
    } else {
        u16::try_from(ec_abi_id)
            .ok()
            .and_then(|id| ExceptionCode::from_abi_id(id).ok())
            .unwrap_or(ExceptionCode::EcAll)
    };
    let mode = TurnCheckingMode::from_abi_code(mode_code);
    let is_io_selector =
        selector == ExceptionCode::EcAll || selector.cobol_name().starts_with("EC-I-O");
    {
        let mut m13 = lock_m13();
        if !m13.staged_turn_files.is_empty() {
            m13.io_turn_state = IoTurnState::ExplicitOverride;
            let en = mode_code != 0;
            let targets = m13.staged_turn_files.clone();
            for fname in targets {
                let _ignored = m13.io_turn_file_overrides.insert(fname, en);
            }
            return 0;
        }
        if is_io_selector {
            m13.io_turn_state = IoTurnState::ExplicitOverride;
            m13.io_turn_file_overrides.clear();
        }
    }
    with_global_runtime(|rt| rt.exceptions_mut().apply_turn(selector, mode));
    0
}

/// Executes `SET LAST EXCEPTION TO OFF`, clearing `LAST EXCEPTION` and any pending statement exception.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `SET LAST EXCEPTION TO OFF` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_last_exception_off() -> i32 {
    with_global_runtime(|rt| rt.exceptions_mut().clear_last_exception());
    lock_m13().pending_stmt_ec = None;
    0
}

/// Alias for [`coblang_rt_m13_last_exception_off`].
#[expect(
    unsafe_code,
    reason = "Audited clean-room `SET LAST EXCEPTION TO OFF` C-ABI alias."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_clear_last_exception() -> i32 {
    coblang_rt_m13_last_exception_off()
}

/// Executes `RAISE [EXCEPTION ec-name]` (`ec_abi_id <= 0` re-raises `LAST EXCEPTION`).
///
/// # Arguments
///
/// * `ec_abi_id` - Target `ExceptionCode::to_abi_id()`, or `<= 0` for bare `RAISE` (`LAST EXCEPTION`).
/// * `loc_ptr` - UTF-8 ISO exception location bytes.
/// * `loc_len` - Byte length of `loc_ptr`.
/// * `stmt_ptr` - UTF-8 statement verb bytes (`"RAISE"`).
/// * `stmt_len` - Byte length of `stmt_ptr`.
///
/// # Safety
///
/// Non-zero `(loc_ptr, loc_len)` and `(stmt_ptr, stmt_len)` must reference readable bytes.
#[expect(unsafe_code, reason = "Audited clean-room `RAISE` C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_raise(
    ec_abi_id: i32,
    loc_ptr: *const u8,
    loc_len: usize,
    stmt_ptr: *const u8,
    stmt_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(loc_b) = (unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_m13_raise", "loc") })
    else {
        return -1;
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(stmt_b) =
        (unsafe { read_raw_slice(stmt_ptr, stmt_len, "coblang_rt_m13_raise", "stmt") })
    else {
        return -1;
    };
    let loc_s = String::from_utf8_lossy(loc_b).into_owned();
    let stmt_s = String::from_utf8_lossy(stmt_b).into_owned();

    let raised_code = with_global_runtime(|rt| {
        if ec_abi_id <= 0 {
            let prev = rt.exceptions().last_record().cloned()?;
            rt.exceptions_mut().raise(ExceptionRecord {
                code: prev.code,
                statement: stmt_s,
                location: loc_s,
                file_name: prev.file_name,
            });
            Some(prev.code)
        } else {
            let code = u16::try_from(ec_abi_id)
                .ok()
                .and_then(|id| ExceptionCode::from_abi_id(id).ok())
                .unwrap_or(ExceptionCode::EcUserException);
            rt.exceptions_mut().raise(ExceptionRecord {
                code,
                statement: stmt_s,
                location: loc_s,
                file_name: String::new(),
            });
            Some(code)
        }
    });

    if let Some(code) = raised_code {
        lock_m13().pending_stmt_ec = Some(code);
    }
    0
}

/// Atomically pops `pending_stmt_ec` at the end of a COBOL statement.
///
/// Returns `0` when no exception occurred or `code.to_abi_id() >= 1` when an enabled/raised exception
/// requires declarative/fatal handling, backfilling `(location, statement)` on `LAST EXCEPTION` if unset.
///
/// # Arguments
///
/// * `loc_ptr` - UTF-8 ISO exception location `"<unit>; <proc>; <line>"`.
/// * `loc_len` - Byte length of `loc_ptr`.
/// * `stmt_ptr` - UTF-8 COBOL verb name.
/// * `stmt_len` - Byte length of `stmt_ptr`.
///
/// # Safety
///
/// Non-zero `(loc_ptr, loc_len)` and `(stmt_ptr, stmt_len)` must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room post-statement exception check C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_take_pending_ec(
    loc_ptr: *const u8,
    loc_len: usize,
    stmt_ptr: *const u8,
    stmt_len: usize,
) -> i32 {
    let popped = lock_m13().pending_stmt_ec.take();
    let Some(code) = popped else {
        return 0;
    };
    // SAFETY: Forwarded from caller preconditions.
    let loc_s =
        unsafe { read_raw_slice(loc_ptr, loc_len, "coblang_rt_m13_take_pending_ec", "loc") }
            .map_or_else(
                |_| String::new(),
                |b| String::from_utf8_lossy(b).into_owned(),
            );
    // SAFETY: Forwarded from caller preconditions.
    let stmt_s =
        unsafe { read_raw_slice(stmt_ptr, stmt_len, "coblang_rt_m13_take_pending_ec", "stmt") }
            .map_or_else(
                |_| String::new(),
                |b| String::from_utf8_lossy(b).into_owned(),
            );

    with_global_runtime(|rt| {
        let cur = rt.exceptions().last_record().cloned();
        let (final_stmt, final_loc, final_file) = match cur {
            Some(rec) if rec.code == code => (
                if rec.statement.is_empty() {
                    stmt_s
                } else {
                    rec.statement
                },
                if rec.location.is_empty() {
                    loc_s
                } else {
                    rec.location
                },
                rec.file_name,
            ),
            _ => (stmt_s, loc_s, String::new()),
        };
        rt.exceptions_mut().raise(ExceptionRecord {
            code,
            statement: final_stmt,
            location: final_loc,
            file_name: final_file,
        });
    });

    i32::from(code.to_abi_id())
}

/// Computes the ISO 2023 specificity score (`3` = exact leaf, `2` = category, `1` = `EC-ALL`, `0` = no match)
/// of `rule_abi_id` against `raised_abi_id`.
///
/// # Arguments
///
/// * `raised_abi_id` - Raised `ExceptionCode::to_abi_id()`.
/// * `rule_abi_id` - Declarative rule `ExceptionCode::to_abi_id()` (`0` = `EC-ALL`).
#[expect(
    unsafe_code,
    reason = "Audited clean-room `USE AFTER EXCEPTION` specificity matcher C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_match_ec(raised_abi_id: i32, rule_abi_id: i32) -> i32 {
    let Some(raised) = u16::try_from(raised_abi_id)
        .ok()
        .and_then(|id| ExceptionCode::from_abi_id(id).ok())
    else {
        return 0;
    };
    let selector = if rule_abi_id <= 0 {
        ExceptionCode::EcAll
    } else {
        let Some(sel) = u16::try_from(rule_abi_id)
            .ok()
            .and_then(|id| ExceptionCode::from_abi_id(id).ok())
        else {
            return 0;
        };
        sel
    };
    if !raised.matches_selector(selector) {
        return 0;
    }
    match selector.level() {
        ExceptionLevel::Leaf => 3,
        ExceptionLevel::Category => 2,
        ExceptionLevel::All => 1,
    }
}

/// Attempts to enter the run-unit `DECLARATIVES` re-entrancy guard (`1` = entered, `0` = blocked nested `USE`).
#[expect(
    unsafe_code,
    reason = "Audited clean-room declarative re-entrancy guard entry C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_enter_decl() -> i32 {
    with_global_runtime(|rt| i32::from(rt.exceptions_mut().enter_declarative().is_ok()))
}

/// Records `RESUME [AT NEXT STATEMENT | AT proc-name]` inside an active declarative section.
///
/// # Arguments
///
/// * `kind` - `0` for `RESUME NEXT STATEMENT`, `1` for `RESUME AT proc-name`.
/// * `target_pid` - Zero-based `ProcedureId` when `kind == 1`.
#[expect(unsafe_code, reason = "Audited clean-room `RESUME` C-ABI entrypoint.")]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_set_resume(kind: i32, target_pid: i32) -> i32 {
    let target = if kind == 1 && target_pid >= 0 {
        ResumeTarget::ProcedureId(u32::try_from(target_pid).unwrap_or(0))
    } else {
        ResumeTarget::NextStatement
    };
    let ok = with_global_runtime(|rt| rt.exceptions_mut().set_resume_target(target).is_ok());
    if ok { 0 } else { -1 }
}

/// Completes a declarative section invocation, releasing the re-entrancy guard and returning:
/// - `0` for `RESUME NEXT STATEMENT` (or non-fatal completion without `RESUME`),
/// - `pid + 1 >= 1` for `RESUME AT proc-name`, or
/// - `-1` when a fatal exception declarative terminated without `RESUME` (caller invokes `@exit(1)`).
///
/// # Arguments
///
/// * `raised_abi_id` - `ExceptionCode::to_abi_id()` that triggered the declarative (`0` for debug declaratives).
#[expect(
    unsafe_code,
    reason = "Audited clean-room declarative epilogue C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_finish_decl(raised_abi_id: i32) -> i64 {
    let (resume, is_fatal, msg) = with_global_runtime(|rt| {
        let r = rt.exceptions().resume_target();
        rt.exceptions_mut().leave_declarative();
        if raised_abi_id <= 0 {
            return (ResumeTarget::NextStatement, false, String::new());
        }
        let code = u16::try_from(raised_abi_id)
            .ok()
            .and_then(|id| ExceptionCode::from_abi_id(id).ok())
            .unwrap_or(ExceptionCode::EcAll);
        let fatal = code.default_severity() == ExceptionSeverity::Fatal;
        let loc = rt.exceptions().exception_location().to_owned();
        let text = format!(
            "libcoblang: fatal exception {} ({loc}): declarative exited without RESUME\n",
            code.cobol_name()
        );
        (r, fatal, text)
    });

    match resume {
        ResumeTarget::NextStatement => 0,
        ResumeTarget::ProcedureId(pid) => i64::from(pid) + 1,
        ResumeTarget::Unset => {
            if is_fatal {
                let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
                let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(msg.as_bytes());
                let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
                with_global_runtime(|rt| rt.set_return_code(1));
                crate::cob_tidy();
                -1
            } else {
                0
            }
        }
    }
}

/// Handles an enabled exception when no `USE AFTER EXCEPTION` declarative matched (or re-entrancy blocked it).
/// Returns `1` when fatal termination requires `@exit(1)` and `0` when non-fatal execution continues.
///
/// # Arguments
///
/// * `raised_abi_id` - Unhandled `ExceptionCode::to_abi_id()`.
/// * `force_fatal` - Non-zero to force fatal termination regardless of default severity.
#[expect(
    unsafe_code,
    reason = "Audited clean-room unhandled exception disposition C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_check_fatal_unhandled(
    raised_abi_id: i32,
    force_fatal: i32,
) -> i32 {
    let Some(code) = u16::try_from(raised_abi_id)
        .ok()
        .and_then(|id| ExceptionCode::from_abi_id(id).ok())
    else {
        return 0;
    };
    if force_fatal == 0 && code.default_severity() != ExceptionSeverity::Fatal {
        return 0;
    }
    let (armed_src, nonfatal_bounds) = {
        let m13 = lock_m13();
        (m13.armed_source_file.clone(), m13.cobol2023_nonfatal_bounds)
    };
    if force_fatal == 0
        && nonfatal_bounds
        && matches!(
            code,
            ExceptionCode::EcBoundSubscript
                | ExceptionCode::EcBoundOdo
                | ExceptionCode::EcBoundRefMod
        )
    {
        return 0;
    }
    let loc = with_global_runtime(|rt| {
        rt.set_return_code(1);
        rt.exceptions().exception_location().to_owned()
    });
    let (mod_src, _) = crate::m12_abi::current_module_source_and_id();
    let eff_file = if !armed_src.is_empty() {
        armed_src
    } else if !mod_src.is_empty() {
        mod_src
    } else {
        String::from("<unknown>")
    };
    let line_tok = loc
        .rsplit(';')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("1");
    let reason = format!("unhandled fatal exception code: {}", code.cobol_name());
    let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
    let _ignored = writeln!(
        crate::cob_lifecycle_abi::HostStderrWriter,
        "libcob: {eff_file}:{line_tok}: error: {reason}"
    );
    emit_runtime_abort_dump(&reason);
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    crate::cob_tidy();
    1
}

/// Alias for [`coblang_rt_m13_check_fatal_unhandled`] with `force_fatal = 0`.
///
/// # Arguments
///
/// * `raised_abi_id` - Unhandled `ExceptionCode::to_abi_id()`.
#[expect(
    unsafe_code,
    reason = "Audited clean-room unhandled exception disposition C-ABI alias."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_unhandled_ec(raised_abi_id: i32) -> i32 {
    coblang_rt_m13_check_fatal_unhandled(raised_abi_id, 0)
}

/// Propagates an unhandled exception out of a unit carrying an ISO-2014 `PROCEDURE DIVISION ... RAISING ...` contract.
///
/// Re-arms `raised_abi_id` when `is_permitted != 0` or substitutes `EC-RAISING-NOT-SPECIFIED`
/// (and clears `EXCEPTION-OBJECT` to `NULL`) when `is_permitted == 0`. Always returns `-2` (`Goback`).
///
/// # Arguments
///
/// * `raised_abi_id` - Unhandled `ExceptionCode::to_abi_id()` inside the exiting unit.
/// * `is_permitted` - Non-zero when `raised_abi_id` (or active OO exception object) matches the `RAISING` clause.
#[expect(
    unsafe_code,
    reason = "Audited clean-room ISO-2014 `RAISING` exception propagation C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_propagate_raising(raised_abi_id: i32, is_permitted: i32) -> i32 {
    let target_code = if is_permitted != 0 {
        u16::try_from(raised_abi_id)
            .ok()
            .and_then(|id| ExceptionCode::from_abi_id(id).ok())
            .unwrap_or(ExceptionCode::EcRaisingNotSpecified)
    } else {
        let exc_obj_ptr = crate::xml_json_oo_abi::coblang_rt_m20_reg_ptr(11);
        // SAFETY: `coblang_rt_m20_reg_ptr(11)` always returns the pinned 8-byte `EXCEPTION-OBJECT` buffer.
        unsafe {
            core::ptr::write_bytes(exc_obj_ptr, 0, 8);
        }
        ExceptionCode::EcRaisingNotSpecified
    };
    with_global_runtime(|rt| {
        let (stmt, loc, fname) = rt.exceptions().last_record().map_or_else(
            || (String::new(), String::new(), String::new()),
            |rec| {
                (
                    rec.statement.clone(),
                    rec.location.clone(),
                    rec.file_name.clone(),
                )
            },
        );
        rt.exceptions_mut().raise(ExceptionRecord {
            code: target_code,
            statement: stmt,
            location: loc,
            file_name: fname,
        });
    });
    lock_m13().pending_stmt_ec = Some(target_code);
    -2
}

/// Sets or clears the single-shot `"FALL THROUGH"` debug suppression latch before `PERFORM` or `GO TO`.
///
/// # Arguments
///
/// * `flag` - Low 4 bits encode mode (`0..=5`); upper bits `flag >> 4` optionally carry 1-based `GO TO` line.
#[expect(
    unsafe_code,
    reason = "Audited clean-room NIST `DB` fallthrough suppression C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_debug_set_suppress(flag: i32) -> i32 {
    let mut m13 = lock_m13();
    if flag <= 0 {
        m13.debug_entry_mode = 0;
        m13.debug_goto_line = 0;
    } else {
        let new_mode = u8::try_from((flag & 0xF).clamp(0, 5)).unwrap_or(0);
        let new_line = flag >> 4;
        if new_line > 0 || new_mode != m13.debug_entry_mode {
            m13.debug_goto_line = new_line;
        }
        m13.debug_entry_mode = new_mode;
    }
    0
}

/// Prepares `01 DEBUG-ITEM` in `dbg_ptr[..dbg_len]` before a NIST CCVS-85 `USE FOR DEBUGGING` hook.
///
/// Returns `1` (after entering the declarative re-entrancy guard) when the declarative section should
/// execute and `0` when suppressed (`COB_SET_DEBUG=N`, re-entrant declarative, or suppressed duplicate
/// `"FALL THROUGH"` after `PERFORM`).
///
/// # Arguments
///
/// * `dbg_ptr` - Mutable `01 DEBUG-ITEM` buffer pointer.
/// * `dbg_len` - Byte length of `dbg_ptr` (`>= 57`).
/// * `line_num` - 1-based source line number (`<= 0` leaves `DEBUG-LINE` spaces).
/// * `name_ptr` - `DEBUG-NAME` text pointer.
/// * `name_len` - Byte length of `name_ptr`.
/// * `sub_cnt` - Number of active subscripts (`0..=3`).
/// * `s1` - Subscript 1 value (when `sub_cnt >= 1`).
/// * `s2` - Subscript 2 value (when `sub_cnt >= 2`).
/// * `s3` - Subscript 3 value (when `sub_cnt >= 3`).
/// * `cont_ptr` - `DEBUG-CONTENTS` payload pointer (or null when `cont_len == 0`).
/// * `cont_len` - Byte length of `cont_ptr`.
///
/// # Safety
///
/// Non-zero slice pointer/length pairs must reference valid memory (`dbg_ptr` exclusively writable).
#[expect(
    unsafe_code,
    reason = "Audited clean-room NIST `DB` `DEBUG-ITEM` preparation C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_debug_prepare(
    dbg_ptr: *mut u8,
    dbg_len: usize,
    line_num: i32,
    name_ptr: *const u8,
    name_len: usize,
    sub_cnt: i32,
    s1: i64,
    s2: i64,
    s3: i64,
    cont_ptr: *const u8,
    cont_len: usize,
) -> i32 {
    if (sub_cnt & 0xFF00) != 0 {
        let req = M13RtControlRequest {
            op_code: sub_cnt,
            line_num,
            name_ptr,
            name_len,
            scalars: (s1, s2, s3),
            cont_ptr,
            cont_len,
        };
        // SAFETY: Forwarded from caller preconditions.
        return unsafe { dispatch_m13_rt_control_op(req) };
    }
    let gnu_gate = (sub_cnt & 0x10) != 0;
    let allow_null_place = (sub_cnt & 0x20) != 0;
    let eff_sub_cnt = sub_cnt & 0x0F;
    let active = with_global_runtime(|rt| {
        if rt.exceptions().declarative_guard() == DeclarativeGuardState::InDeclarative {
            return false;
        }
        if let Some(raw_env) = rt.lookup_env("COB_SET_DEBUG") {
            let sw = parse_cob_set_debug(&raw_env);
            rt.debug_item_mut().set_runtime_switch(sw);
            if gnu_gate && sw != coblang_rt_core::exceptions::DebugRuntimeSwitch::ForceEnabled {
                return false;
            }
        } else {
            rt.debug_item_mut().set_runtime_switch(
                coblang_rt_core::exceptions::DebugRuntimeSwitch::DefaultFromProgram,
            );
            if gnu_gate {
                return false;
            }
        }
        rt.debug_item()
            .is_active_for_program(ProgramDebugMode::WithDebuggingMode)
    });
    if !active {
        return 0;
    }

    let cont_vec_init = if allow_null_place && cont_len > 0 && cont_ptr.is_null() {
        b"<NULL>".to_vec()
    } else {
        // SAFETY: Forwarded from caller preconditions; `cont_vec` copied before taking mutable `dbg_slice`.
        let Ok(cont_raw) =
            (unsafe { read_raw_slice(cont_ptr, cont_len, "coblang_rt_m13_debug_prepare", "cont") })
        else {
            return 0;
        };
        cont_raw.to_vec()
    };
    let Some((cont_vec, eff_line)) = apply_debug_entry_transition(cont_vec_init, line_num) else {
        return 0;
    };

    let line_s = if eff_line > 0 {
        format!("{eff_line:>6}")
    } else {
        String::new()
    };
    // SAFETY: Forwarded from caller preconditions.
    let Ok(name_b) =
        (unsafe { read_raw_slice(name_ptr, name_len, "coblang_rt_m13_debug_prepare", "name") })
    else {
        return 0;
    };
    let name_s = String::from_utf8_lossy(name_b).into_owned();
    // SAFETY: Forwarded from caller preconditions (`cont_vec` already cloned if aliasing `dbg_ptr`).
    let Ok(dbg_slice) =
        (unsafe { write_raw_slice(dbg_ptr, dbg_len, "coblang_rt_m13_debug_prepare", "dbg") })
    else {
        return 0;
    };

    let clamp_sub = |v: i64| i16::try_from(v.clamp(-9999, 9999)).unwrap_or(0);
    let subs = [
        (eff_sub_cnt >= 1).then(|| clamp_sub(s1)),
        (eff_sub_cnt >= 2).then(|| clamp_sub(s2)),
        (eff_sub_cnt >= 3).then(|| clamp_sub(s3)),
    ];

    with_global_runtime(|rt| {
        let _ignored = rt.exceptions_mut().enter_declarative();
        let di = rt.debug_item_mut();
        di.populate(&line_s, &name_s, subs, &cont_vec);
        di.write_into_buffer(dbg_slice);
    });
    1
}

/// Applies `START PROGRAM` / `FALL THROUGH` / `PERFORM LOOP` latch transitions for `DEBUG-ITEM`,
/// returning `None` when the event is suppressed.
///
/// # Arguments
///
/// * `cont_vec` - Initial `DEBUG-CONTENTS` bytes.
/// * `line_num` - Default 1-based source line number.
pub(super) fn apply_debug_entry_transition(
    mut cont_vec: Vec<u8>,
    line_num: i32,
) -> Option<(Vec<u8>, i32)> {
    let mut eff_line = line_num;
    {
        let mut m13 = lock_m13();
        if cont_vec.as_slice() == b"START PROGRAM" {
            if m13.debug_entry_mode != 0 {
                m13.debug_entry_mode = 0;
                m13.debug_goto_line = 0;
                return None;
            }
        } else if cont_vec.as_slice() == b"FALL THROUGH" {
            let mode = m13.debug_entry_mode;
            let gl = m13.debug_goto_line;
            m13.debug_entry_mode = 0;
            m13.debug_goto_line = 0;
            drop(m13);
            match mode {
                1 => return None,
                2 => {
                    cont_vec.clear();
                    if gl > 0 {
                        eff_line = gl;
                    }
                }
                3 => cont_vec = b"SORT INPUT".to_vec(),
                4 => cont_vec = b"SORT OUTPUT".to_vec(),
                5 => cont_vec = b"MERGE OUTPUT".to_vec(),
                _ => {}
            }
        } else if cont_vec.as_slice() == b"PERFORM LOOP" {
            m13.debug_entry_mode = 1;
            m13.debug_goto_line = 0;
        } else {
            m13.debug_entry_mode = 0;
            m13.debug_goto_line = 0;
        }
    }
    Some((cont_vec, eff_line))
}

/// Dispatches extended `0x1xx` M13 runtime control-flow, exception, trace, and profiling opcodes
/// multiplexed through [`coblang_rt_m13_debug_prepare`].
///
/// # Arguments
///
/// * `req` - [`M13RtControlRequest`] carrying opcode, source location, scalar operands, and slice pointers.
///
/// # Safety
///
/// Non-zero `(req.name_ptr, req.name_len)` and `(req.cont_ptr, req.cont_len)` pairs must reference readable bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room slice reads for M13 control-flow, exception, trace, and profiling hooks."
)]
pub(super) unsafe fn dispatch_m13_rt_control_op(req: M13RtControlRequest) -> i32 {
    let M13RtControlRequest {
        op_code,
        line_num,
        name_ptr,
        name_len,
        scalars: (s1, s2, s3),
        cont_ptr,
        cont_len,
    } = req;
    // SAFETY: Forwarded from caller preconditions.
    let Ok(name_b) =
        (unsafe { read_raw_slice(name_ptr, name_len, "dispatch_m13_rt_control_op", "name") })
    else {
        return -1;
    };
    let name_s = String::from_utf8_lossy(name_b);
    if op_code == 0x10B {
        return handle_m13_dump_item_reg(&name_s, s1, s2, s3, cont_ptr, cont_len);
    }
    if op_code == 0x10D {
        // SAFETY: Forwarded from caller preconditions (`cont_ptr` points to an 8-byte writable canary buffer when non-null).
        return unsafe { handle_m13_mem_canary_init(&name_s, cont_ptr.cast_mut(), cont_len) };
    }
    if op_code == 0x10E {
        // SAFETY: Registered canary addresses refer to live module-scoped 8-byte guard slots.
        return unsafe { handle_m13_mem_canary_check(&name_s, line_num) };
    }
    // SAFETY: Forwarded from caller preconditions.
    let Ok(cont_b) =
        (unsafe { read_raw_slice(cont_ptr, cont_len, "dispatch_m13_rt_control_op", "cont") })
    else {
        return -1;
    };
    let cont_s = String::from_utf8_lossy(cont_b);
    match op_code {
        0x100 => {
            let reason = format!("code execution leaving {cont_s}");
            let _ignored = writeln!(
                crate::cob_lifecycle_abi::HostStderrWriter,
                "libcob: {name_s}:{line_num}: error: {reason}"
            );
            emit_runtime_abort_dump(&reason);
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            -2
        }
        0x101 => {
            if let Ok(id_u16) = u16::try_from(s1)
                && let Ok(code) = ExceptionCode::from_abi_id(id_u16)
            {
                let (loc_part, verb_part) = cont_s.split_once('\t').unwrap_or((&cont_s, "COMPUTE"));
                note_runtime_exception(code, verb_part, loc_part, s2 == 0);
                if !name_s.is_empty() {
                    let mut m13 = lock_m13();
                    m13.armed_source_file.clear();
                    m13.armed_source_file.push_str(&name_s);
                }
            }
            0
        }
        0x102..=0x105 => {
            handle_m13_prof_control_op(op_code, line_num, &name_s, &cont_s, s1, s2, s3)
        }
        0x106 | 0x107 => handle_m13_trace_control_op(op_code, line_num, &name_s, &cont_s, s1),
        0x108 => {
            if let (Ok(b0), Ok(b1)) = (u8::try_from(s1), u8::try_from(s2))
                && [b0, b1] != *b"00"
            {
                let (loc_part, verb_part) = cont_s.split_once('\t').unwrap_or((&cont_s, "OPEN"));
                {
                    let mut m13 = lock_m13();
                    m13.armed_stmt_location.clear();
                    m13.armed_stmt_location.push_str(loc_part);
                    m13.armed_stmt_verb.clear();
                    m13.armed_stmt_verb.push_str(verb_part);
                }
                note_io_exception([b0, b1], &name_s);
            }
            0
        }
        0x109..=0x10C => handle_m13_dump_frame_op(op_code, line_num, &name_s, &cont_s, s1),
        _ => 0,
    }
}
