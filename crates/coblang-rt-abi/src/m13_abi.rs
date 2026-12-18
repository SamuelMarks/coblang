//! Audited clean-room C-ABI entrypoints for Milestone M13 (`>>TURN`, `SET LAST EXCEPTION TO OFF`,
//! `RAISE`, `RESUME`, `DECLARATIVES` `USE AFTER EXCEPTION` specificity & re-entrancy dispatch,
//! recursive `FUNCTION-ID`/`PROGRAM-ID` frame snapshots, and NIST CCVS-85 `DB` `DEBUG-ITEM` hooks).

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Fast relaxed flag tracking whether [`M13ProcessState::armed_stmt_location`] or `armed_stmt_verb` is currently non-empty.
static STMT_LOC_ARMED: AtomicBool = AtomicBool::new(false);

use coblang_rt_core::exceptions::{
    DeclarativeGuardState, DumpDestination, DumpRichRow, DumpSectionBlock, DumpSectionKind,
    DumpStackFrame, DumpValueSpec, ExceptionCode, ExceptionLevel, ExceptionRecord,
    ExceptionSeverity, MEMORY_CHECK_CANARY, ProgramDebugMode, RenderedRichModuleDump, ResumeTarget,
    TurnCheckingMode, format_cob_stacktrace, format_dump_typed_bytes,
    format_rich_module_dump_report, parse_cob_set_debug, resolve_dump_destination,
    verify_memory_canary,
};
use coblang_rt_core::with_global_runtime;

use crate::{read_raw_slice, write_raw_slice};

/// Registered live variable binding inside an active `-fdump` module frame.
#[derive(Clone)]
struct RegisteredDumpItem {
    /// Non-zero unique slot index within the module (used for in-place `BASED`/`LINKAGE` pointer refresh).
    slot_id: u32,
    /// Owning data section (`FILE`, `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`).
    section: DumpSectionKind,
    /// Optional `FD` connector name when `section == DumpSectionKind::FileSection`.
    fd_name: String,
    /// COBOL hierarchy level (`1..=49` or `77`).
    level: u8,
    /// Data-item display name.
    name: String,
    /// 1-based `OCCURS` subscripts from outermost to innermost.
    subscripts: Vec<u32>,
    /// Typed storage formatting descriptor.
    value_spec: DumpValueSpec,
    /// Live storage address (`0` when `BASED`/`LINKAGE` base pointer is `NULL`).
    addr: usize,
    /// Byte length of the storage region.
    byte_len: usize,
}

/// Active call-stack & `-fdump` frame pushed on module entry.
#[derive(Clone)]
struct RegisteredDumpModule {
    /// Call-stack frame metadata (`module_name`, `entry_name`, `entry_file`, `entry_line`, `last_verb`, `locations`).
    stack_frame: DumpStackFrame,
    /// Compile timestamp label (`"Jan 25 2002 12:00:00"`).
    compile_time: String,
    /// Whether `-fdump` variable dumping is enabled for this module.
    dump_enabled: bool,
    /// Registered variable rows in declaration order.
    items: Vec<RegisteredDumpItem>,
    /// Currently open `FD` names in this module (`OPEN` without subsequent explicit `CLOSE`).
    open_fds: std::collections::BTreeSet<String>,
    /// Registered 2-byte `FILE STATUS` variable addresses (`fd_name -> addr`).
    fd_status_addrs: std::collections::BTreeMap<String, usize>,
}

/// Registered 8-byte `-fmemory-check` canary slot.
#[derive(Clone)]
struct RegisteredMemoryCanary {
    /// Enclosing `PROGRAM-ID`.
    module_name: String,
    /// Guarded data-item name preceding the canary.
    item_name: String,
    ///Exposed memory address of the 8-byte canary buffer.
    addr: usize,
}

/// Saved `(address, bytes)` snapshot for recursive `LOCAL-STORAGE`, `LINKAGE`, and `PERFORM` frames.
struct SavedMemorySlot {
    /// Original global/static storage address (`usize` so `M13ProcessState` is `Send`).
    addr: usize,
    /// Captured byte contents prior to nested invocation.
    bytes: Vec<u8>,
}

/// Complete saved outer invocation state for a recursive `FUNCTION-ID` or `PROGRAM-ID` call.
struct RecursiveSaveFrame {
    /// Saved static memory buffers (`LOCAL-STORAGE`, `LINKAGE` base slots, `PERFORM` stacks).
    slots: Vec<SavedMemorySlot>,
    /// Saved outer `DecimalEvalStack` so nested `COMPUTE` / `IF` expressions do not clobber outer operands.
    saved_dec_stack: coblang_rt_core::field_ops::DecimalEvalStack,
}

/// Tracks whether an explicit `>>TURN` directive has modified `EC-ALL` or `EC-I-O*` checking in this run unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum IoTurnState {
    /// No explicit `>>TURN EC-ALL` / `>>TURN EC-I-O*` directive has executed yet.
    #[default]
    ImplicitDefault,
    /// An explicit `>>TURN` directive modified `EC-ALL` or `EC-I-O*` checking.
    ExplicitOverride,
}

/// Process-wide Milestone M13 pending-declarative, debug-latch, and recursive-frame staging state.
#[derive(Default)]
struct M13ProcessState {
    /// Pending enabled exception awaiting post-statement `CheckException` dispatch.
    pending_stmt_ec: Option<ExceptionCode>,
    /// Pre-armed ISO `"<unit>; <proc>; <line>"` location for inline `ON SIZE ERROR` statements.
    armed_stmt_location: String,
    /// Pre-armed source filename (e.g. `"prog.cob"`) for `libcob:` fatal diagnostics.
    armed_source_file: String,
    /// Pre-armed COBOL verb name for inline `ON SIZE ERROR` statements.
    armed_stmt_verb: String,
    /// Paragraph entry transition mode (`0` = fallthrough, `1` = suppress after `PERFORM`, `2` = `SPACES` after `GO TO`).
    debug_entry_mode: u8,
    /// 1-based source line of the transferring `GO TO` when `debug_entry_mode == 2`.
    debug_goto_line: i32,
    /// Whether `Cobol2023` non-fatal `EC-BOUND-*` mode is active (`>>TURN` without `-debug`).
    cobol2023_nonfatal_bounds: bool,
    /// Whether `GnuCOBOL` `-debug` / `-fec=data` fatal numeric `MOVE` checking is active (`0030`).
    gnu_debug_numeric_check: bool,
    /// Active recursive invocation stack saving outer `LOCAL-STORAGE`, `LINKAGE`, `PERFORM`, and RPN decimal stack.
    recursive_frames: Vec<RecursiveSaveFrame>,
    /// Active outer-to-inner `-fdump` / `COB_STACKTRACE` module call frames.
    dump_modules: Vec<RegisteredDumpModule>,
    /// Active `-fmemory-check` 8-byte canary slots.
    memory_canaries: Vec<RegisteredMemoryCanary>,
    /// Default module stem captured on first `-fprof` event for run-unit exit CSV emission.
    prof_default_stem: String,
    /// Default source filename captured on first `-fprof` event for `$f` expansion.
    prof_default_src: String,
    /// `(module_id, line_num)` of an immediately preceding `PROF:LEAVE:3:0` paragraph-end hook (`0219`/`0220`).
    prof_last_para_leave: Option<(String, i32)>,
    /// File names staged immediately prior to file-scoped `>>TURN EC-I-O <file...>` calls.
    staged_turn_files: Vec<String>,
    /// Whether an explicit `>>TURN` directive has modified `EC-ALL` or `EC-I-O*` checking in this run unit.
    io_turn_state: IoTurnState,
    /// Per-file `EC-I-O*` override flags (`UPPERCASE_FILE_NAME -> enabled`) set by `>>TURN EC-I-O <file>`.
    io_turn_file_overrides: std::collections::BTreeMap<String, bool>,
}

/// Returns the singleton [`M13ProcessState`] mutex.
fn global_m13_state() -> &'static Mutex<M13ProcessState> {
    /// Singleton M13 pending-exception and recursive-frame mutex.
    static STATE: OnceLock<Mutex<M13ProcessState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(M13ProcessState::default()))
}

/// Locks [`global_m13_state`], recovering cleanly if poisoned.
fn lock_m13() -> MutexGuard<'static, M13ProcessState> {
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
fn apply_debug_entry_transition(mut cont_vec: Vec<u8>, line_num: i32) -> Option<(Vec<u8>, i32)> {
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

/// Encapsulates scalar and raw-slice register arguments for extended `0x1xx` M13 runtime control opcodes.
#[derive(Debug, Clone, Copy)]
struct M13RtControlRequest {
    /// Extended M13 opcode (`0x100..=0x10E`).
    op_code: i32,
    /// 1-based COBOL source line number.
    line_num: i32,
    /// UTF-8 source or module metadata pointer.
    name_ptr: *const u8,
    /// Byte length of `name_ptr`.
    name_len: usize,
    /// Auxiliary 64-bit integer operands `(s1, s2, s3)`.
    scalars: (i64, i64, i64),
    /// UTF-8 target or payload pointer.
    cont_ptr: *const u8,
    /// Byte length of `cont_ptr`.
    cont_len: usize,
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
unsafe fn dispatch_m13_rt_control_op(req: M13RtControlRequest) -> i32 {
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

/// Handles `-fdump` / `COB_STACKTRACE` frame lifecycle opcodes (`0x109`, `0x10A`, `0x10C`).
///
/// # Arguments
///
/// * `op_code` - `0x109` (`ENTER`), `0x10A` (`LOC`), or `0x10C` (`LEAVE`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - Tab-separated `module_name` and `source_file`.
/// * `cont_s` - Tab-separated `entry_or_proc` and `compile_time_or_verb`.
/// * `s1` - Non-zero when `-fdump` variable dumping is enabled on the module (`0x109`).
fn handle_m13_dump_frame_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
) -> i32 {
    let (mod_name, src_file) = name_s.split_once('\t').unwrap_or((name_s, name_s));
    let line_u = u32::try_from(line_num.max(0)).unwrap_or(0);
    let mut m13 = lock_m13();
    match op_code {
        0x109 => {
            let (ent_name, comp_ts) = cont_s
                .split_once('\t')
                .unwrap_or((cont_s, "Jan 25 2002 12:00:00"));
            m13.dump_modules.push(RegisteredDumpModule {
                stack_frame: DumpStackFrame {
                    module_name: String::from(mod_name),
                    entry_name: String::from(if ent_name.is_empty() {
                        mod_name
                    } else {
                        ent_name
                    }),
                    entry_file: String::from(src_file),
                    entry_line: line_u,
                    last_verb: String::new(),
                    locations: Vec::new(),
                },
                compile_time: String::from(comp_ts),
                dump_enabled: s1 != 0,
                items: Vec::new(),
                open_fds: std::collections::BTreeSet::new(),
                fd_status_addrs: std::collections::BTreeMap::new(),
            });
        }
        0x10A => {
            let (proc_lbl, verb) = cont_s.split_once('\t').unwrap_or(("", cont_s));
            if let Some(ctrl) = proc_lbl.strip_prefix('\x01') {
                if let Some(top) = m13.dump_modules.last_mut() {
                    match ctrl {
                        "PUSH" => {
                            top.stack_frame
                                .locations
                                .insert(0, (String::new(), String::new(), 0));
                        }
                        "POP" => {
                            if !top.stack_frame.locations.is_empty() {
                                let _ignored = top.stack_frame.locations.remove(0);
                            }
                        }
                        "FD_OPEN" => {
                            let _ignored = top.open_fds.insert(String::from(verb));
                        }
                        "FD_CLOSE" => {
                            let _ignored = top.open_fds.remove(verb);
                        }
                        "FALLTHROUGH" if top.stack_frame.locations.len() <= 1 => {
                            let _ignored = m13.dump_modules.pop();
                        }
                        _ => {}
                    }
                }
                return 0;
            }
            crate::cob_lifecycle_abi::record_signal_stmt_location(&format!("{src_file}:{line_u}"));
            if let Some(top) = m13.dump_modules.last_mut() {
                if !verb.is_empty() {
                    top.stack_frame.last_verb.clear();
                    top.stack_frame.last_verb.push_str(verb);
                }
                let loc_tuple = (String::from(proc_lbl), String::from(src_file), line_u);
                if let Some(first) = top.stack_frame.locations.first_mut() {
                    *first = loc_tuple;
                } else {
                    top.stack_frame.locations.push(loc_tuple);
                }
            }
        }
        _ => {
            let _ignored = m13.dump_modules.pop();
        }
    }
    0
}

/// Registers or refreshes a live `-fdump` variable descriptor (`0x10B`) on the innermost [`RegisteredDumpModule`].
///
/// # Arguments
///
/// * `item_name` - COBOL data-item display name (or `"{fd}\t{name}\t{subs}"` when typed).
/// * `s1` - [`DumpSectionKind`] ABI code (`0..=3`).
/// * `s2` - Packed `(level, DumpValueSpec)` descriptor word.
/// * `s3` - Legacy 1-based subscript (`LegacyRaw`) or `(extra_offset << 32) | slot_id`.
/// * `ptr` - Live storage pointer (`null` when unallocated `BASED`/`LINKAGE`).
/// * `byte_len` - Storage byte length.
fn handle_m13_dump_item_reg(
    item_name: &str,
    s1: i64,
    s2: i64,
    s3: i64,
    ptr: *const u8,
    byte_len: usize,
) -> i32 {
    let section = DumpSectionKind::from_abi_code(s1);
    let (level, value_spec) = DumpValueSpec::from_packed_bits(s2);
    let raw_addr = if ptr.is_null() {
        0
    } else {
        ptr.expose_provenance()
    };
    let mut m13 = lock_m13();
    let Some(top) = m13.dump_modules.last_mut() else {
        return 0;
    };
    if let Some(fd_st_name) = item_name.strip_prefix("\x01FD_STATUS\t") {
        if raw_addr != 0 {
            let _ignored = top
                .fd_status_addrs
                .insert(String::from(fd_st_name), raw_addr);
        }
        drop(m13);
        return 0;
    }
    if matches!(value_spec, DumpValueSpec::LegacyRaw { .. }) {
        let subscripts = u32::try_from(s3)
            .ok()
            .filter(|&v| v > 0)
            .into_iter()
            .collect();
        top.items.push(RegisteredDumpItem {
            slot_id: 0,
            section,
            fd_name: String::new(),
            level,
            name: String::from(item_name),
            subscripts,
            value_spec,
            addr: raw_addr,
            byte_len,
        });
        drop(m13);
        return 0;
    }
    let s3_u = s3.cast_unsigned();
    let slot_id = u32::try_from(s3_u & 0xFFFF_FFFF).unwrap_or(0);
    let extra_off = usize::try_from(s3_u >> 32).unwrap_or(0);
    let addr = if raw_addr == 0 {
        0
    } else {
        raw_addr.saturating_add(extra_off)
    };
    if slot_id > 0
        && let Some(existing) = top.items.iter_mut().find(|it| it.slot_id == slot_id)
    {
        existing.addr = addr;
        return 0;
    }
    let mut parts = item_name.splitn(3, '\t');
    let (fd_name, clean_name, subs_csv) = match (parts.next(), parts.next(), parts.next()) {
        (Some(fd), Some(nm), Some(sb)) => (String::from(fd), String::from(nm), sb),
        _ => (String::new(), String::from(item_name), ""),
    };
    let subscripts: Vec<u32> = subs_csv
        .split(',')
        .filter_map(|tok| tok.parse::<u32>().ok().filter(|&v| v > 0))
        .collect();
    top.items.push(RegisteredDumpItem {
        slot_id,
        section,
        fd_name,
        level,
        name: clean_name,
        subscripts,
        value_spec,
        addr,
        byte_len,
    });
    0
}

/// Initializes an 8-byte `-fmemory-check` canary slot (`0x10D`) and registers it for bounds verification.
///
/// # Arguments
///
/// * `meta` - Tab-separated `module_name` and `item_name`.
/// * `ptr` - Writable pointer to the 8-byte canary slot.
/// * `len` - Byte length of `ptr` (must be `>= 8`).
///
/// # Safety
///
/// When `!ptr.is_null()` and `len >= 8`, `ptr` must reference at least 8 writable module-storage bytes.
#[expect(
    unsafe_code,
    reason = "Writes 8-byte MEMORY_CHECK_CANARY into compiler-synthesized guard storage."
)]
unsafe fn handle_m13_mem_canary_init(meta: &str, ptr: *mut u8, len: usize) -> i32 {
    if ptr.is_null() || len < MEMORY_CHECK_CANARY.len() {
        return 0;
    }
    // SAFETY: Caller guarantees `ptr` points to an 8-byte writable compiler-synthesized guard item.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr, MEMORY_CHECK_CANARY.len()) };
    dst.copy_from_slice(&MEMORY_CHECK_CANARY);
    let (mod_name, item_name) = meta.split_once('\t').unwrap_or(("prog", meta));
    let addr = ptr.expose_provenance();
    let mut m13 = lock_m13();
    if !m13.memory_canaries.iter().any(|c| c.addr == addr) {
        m13.memory_canaries.push(RegisteredMemoryCanary {
            module_name: String::from(mod_name),
            item_name: String::from(item_name),
            addr,
        });
    }
    0
}

/// Verifies all active `-fmemory-check` canary slots (`0x10E`), returning `-2` on corruption.
///
/// # Arguments
///
/// * `src_file` - Source filename at check site.
/// * `line_num` - 1-based source line at check site.
///
/// # Safety
///
/// Every registered canary address in `memory_canaries` must reference a live 8-byte module-storage slot.
#[expect(
    unsafe_code,
    reason = "Reads 8-byte MEMORY_CHECK_CANARY from compiler-synthesized guard storage."
)]
unsafe fn handle_m13_mem_canary_check(src_file: &str, line_num: i32) -> i32 {
    let canaries = lock_m13().memory_canaries.clone();
    let line_u = u32::try_from(line_num.max(0)).unwrap_or(0);
    for c in &canaries {
        let ptr = std::ptr::with_exposed_provenance::<u8>(c.addr);
        // SAFETY: `c.addr` was registered from a live 8-byte guard slot in `handle_m13_mem_canary_init`.
        let actual = unsafe { core::slice::from_raw_parts(ptr, MEMORY_CHECK_CANARY.len()) };
        if let Some(diag) =
            verify_memory_canary(&c.module_name, &c.item_name, src_file, line_u, actual)
        {
            let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(diag.as_bytes());
            emit_runtime_abort_dump("memory corruption");
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            return -2;
        }
    }
    0
}

/// Checks whether Win32 `MEMORY_BASIC_INFORMATION` `(state, protect)` flags allow safe byte reads.
///
/// # Arguments
///
/// * `state` - `MEMORY_BASIC_INFORMATION::State` (`MEM_COMMIT = 0x1000`).
/// * `protect` - `MEMORY_BASIC_INFORMATION::Protect` (`PAGE_*` bitmask).
#[must_use]
pub const fn is_win32_mbi_readable(state: u32, protect: u32) -> bool {
    /// `MEM_COMMIT` (`0x1000`).
    const MEM_COMMIT: u32 = 0x1000;
    /// `PAGE_NOACCESS | PAGE_GUARD` (`0x01 | 0x100`).
    const UNREADABLE_FLAGS: u32 = 0x0101;
    /// `PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY`.
    const READABLE_FLAGS: u32 = 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80;
    state == MEM_COMMIT && (protect & UNREADABLE_FLAGS) == 0 && (protect & READABLE_FLAGS) != 0
}

/// Checks whether `[addr, addr + len)` lies within `[1, linear_memory_pages * 65536]` on WebAssembly.
///
/// # Arguments
///
/// * `addr` - Candidate linear-memory byte address (`0` is rejected as null).
/// * `len` - Byte span to validate.
/// * `linear_memory_pages` - Active 64-KiB WASM linear-memory page count (`memory.size`).
#[must_use]
pub const fn is_readable_wasm_linear_range(
    addr: usize,
    len: usize,
    linear_memory_pages: usize,
) -> bool {
    if addr == 0 {
        return false;
    }
    if len == 0 {
        return true;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    end <= linear_memory_pages.saturating_mul(65_536)
}

/// Probes whether `[addr, addr + len)` is mapped and readable in the current process address space
/// without risking a nested `SIGSEGV` / SEH fault (`0152`).
///
/// Uses a non-blocking POSIX pipe on Unix (`EFAULT`), `VirtualQuery` region walking on Windows,
/// and exact linear-memory `memory.size` bounds checking on WebAssembly.
///
/// # Arguments
///
/// * `addr` - Starting virtual address (`!= 0`).
/// * `len` - Byte span to validate.
#[must_use]
pub fn is_readable_memory_range(addr: usize, len: usize) -> bool {
    if addr == 0 {
        return false;
    }
    if len == 0 {
        return true;
    }
    #[cfg(unix)]
    {
        is_readable_memory_range_unix(addr, len)
    }
    #[cfg(windows)]
    {
        is_readable_memory_range_windows(addr, len)
    }
    #[cfg(target_arch = "wasm32")]
    {
        is_readable_wasm_linear_range(addr, len, core::arch::wasm32::memory_size::<0>())
    }
    #[cfg(target_arch = "wasm64")]
    {
        is_readable_wasm_linear_range(addr, len, core::arch::wasm64::memory_size::<0>())
    }
}

#[cfg(unix)]
/// Kernel-assisted `pipe` + `write` (`EFAULT`) memory probe on Unix.
///
/// # Arguments
///
/// * `addr` - Non-zero starting virtual address.
/// * `len` - Positive byte length.
fn is_readable_memory_range_unix(addr: usize, len: usize) -> bool {
    /// Cached `(read_fd, write_fd)` pipe pair used for safe kernel-assisted `EFAULT` page probes.
    static PROBE_PIPE: OnceLock<Mutex<(i32, i32)>> = OnceLock::new();

    #[expect(
        unsafe_code,
        reason = "POSIX `pipe`, `write`, and `read` declarations for safe kernel `EFAULT` memory probing."
    )]
    unsafe extern "C" {
        /// Creates an unidirectional POSIX pipe storing `[read_fd, write_fd]` in `fds`.
        ///
        /// # Arguments
        ///
        /// * `fds` - Pointer to two writable `i32` file-descriptor slots.
        fn pipe(fds: *mut i32) -> i32;
        /// Reads up to `count` bytes from file descriptor `fd` into `buf`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open readable file descriptor.
        /// * `buf` - Destination buffer pointer.
        /// * `count` - Byte count to read.
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        /// Writes up to `count` bytes from `buf` to file descriptor `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open writable file descriptor.
        /// * `buf` - Candidate user virtual address to validate and copy.
        /// * `count` - Byte count to write.
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
    }

    let mtx = PROBE_PIPE.get_or_init(|| {
        let mut fds = [-1_i32; 2];
        #[expect(unsafe_code, reason = "Creates process-lifetime 2-fd probe pipe.")]
        // SAFETY: `fds` points to 2 writable `i32` slots on stack.
        let _ignored = unsafe { pipe(fds.as_mut_ptr()) };
        Mutex::new(<(i32, i32)>::from(fds))
    });
    let guard = mtx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (rd_fd, wr_fd) = *guard;

    let last = addr.saturating_add(len - 1);
    let mut cur = addr;
    let all_ok = loop {
        let ptr = std::ptr::with_exposed_provenance::<core::ffi::c_void>(cur);
        let mut sink = 0_u8;
        #[expect(
            unsafe_code,
            reason = "Kernel `write` validates user virtual address `ptr` and returns `-1` (`EFAULT`) without faulting."
        )]
        // SAFETY: Kernel checks `ptr` readability inside `write` and writes 1 byte into `sink` via `read` on success.
        let ok = unsafe {
            let nw = write(wr_fd, ptr, 1);
            if nw == 1 {
                let _ignored = read(rd_fd, (&raw mut sink).cast::<core::ffi::c_void>(), 1);
                true
            } else {
                false
            }
        };
        if !ok {
            break false;
        }
        if cur >= last {
            break true;
        }
        let next_page = (cur | 4095).saturating_add(1);
        cur = if next_page > last { last } else { next_page };
    };
    drop(guard);
    all_ok
}

#[cfg(windows)]
/// Non-faulting `VirtualQuery` region-walking memory probe on Windows.
///
/// # Arguments
///
/// * `addr` - Non-zero starting virtual address.
/// * `len` - Positive byte length.
fn is_readable_memory_range_windows(addr: usize, len: usize) -> bool {
    /// Win32 64-bit `MEMORY_BASIC_INFORMATION` layout (`48` bytes on `x64` and `ARM64`).
    #[repr(C)]
    struct Win32MemoryBasicInfo {
        /// Page-aligned region base address.
        base_address: usize,
        /// Original `VirtualAlloc` base address.
        allocation_base: usize,
        /// Initial protection flags.
        allocation_protect: u32,
        /// Partition ID.
        partition_id: u16,
        /// Region byte size.
        region_size: usize,
        /// `MEM_COMMIT` / `MEM_RESERVE` / `MEM_FREE`.
        state: u32,
        /// Current `PAGE_*` protection flags.
        protect: u32,
        /// `MEM_IMAGE` / `MEM_MAPPED` / `MEM_PRIVATE`.
        mem_type: u32,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32!VirtualQuery` declaration for non-faulting virtual memory inspection."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Queries page-state and protection metadata for the region containing `lpAddress`.
        ///
        /// # Arguments
        ///
        /// * `lpAddress` - Virtual address to query.
        /// * `lpBuffer` - Output `MEMORY_BASIC_INFORMATION` buffer.
        /// * `dwLength` - Byte size of `lpBuffer`.
        fn VirtualQuery(
            lpAddress: *const core::ffi::c_void,
            lpBuffer: *mut Win32MemoryBasicInfo,
            dwLength: usize,
        ) -> usize;
    }

    let Some(end_excl) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end_excl {
        let mut mbi = Win32MemoryBasicInfo {
            base_address: 0,
            allocation_base: 0,
            allocation_protect: 0,
            partition_id: 0,
            region_size: 0,
            state: 0,
            protect: 0,
            mem_type: 0,
        };
        #[expect(
            unsafe_code,
            reason = "Audited `VirtualQuery` call into stack-allocated `Win32MemoryBasicInfo`."
        )]
        // SAFETY: `mbi` is a valid aligned stack buffer passed with its exact `size_of` byte length.
        let queried = unsafe {
            VirtualQuery(
                std::ptr::with_exposed_provenance(cur),
                &raw mut mbi,
                size_of::<Win32MemoryBasicInfo>(),
            )
        };
        if queried == 0 || !is_win32_mbi_readable(mbi.state, mbi.protect) {
            return false;
        }
        cur = mbi.base_address.saturating_add(mbi.region_size.max(4096));
    }
    true
}

/// Emits `COB_STACKTRACE` and/or `-fdump` variable dump output on abnormal runtime termination.
///
/// # Arguments
///
/// * `reason` - Human-readable abort cause (`"unhandled fatal exception code: ..."`).
pub fn emit_runtime_abort_dump(reason: &str) {
    let modules = lock_m13().dump_modules.clone();
    if modules.is_empty() {
        return;
    }
    let (dump_env, stacktrace_stderr_on, arg0_opt) = with_global_runtime(|rt| {
        let df = rt.lookup_env("COB_DUMP_FILE");
        let st_env = rt.lookup_env("COB_STACKTRACE");
        let stderr_on = st_env.as_deref().is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_uppercase().as_str(),
                "1" | "Y" | "YES" | "TRUE" | "ON"
            )
        });
        let a0 = rt.args().first().cloned().filter(|s| !s.is_empty());
        (df, stderr_on, a0)
    });
    let frames: Vec<DumpStackFrame> = modules.iter().map(|m| m.stack_frame.clone()).collect();
    let fallback_arg0 = arg0_opt.or_else(|| {
        crate::rt_pal::rt_args()
            .into_iter()
            .next()
            .filter(|s| !s.is_empty())
    });
    let default_started = frames.first().map_or("", |f| f.module_name.as_str());
    let started_by = fallback_arg0.as_deref().unwrap_or(default_started);
    let stack_text = format_cob_stacktrace(&frames, started_by);

    let any_dump = modules.iter().any(|m| m.dump_enabled);
    let dest = resolve_dump_destination(dump_env.as_deref());
    if !any_dump || dest == DumpDestination::Disabled {
        if stacktrace_stderr_on {
            let _ignored = writeln!(crate::cob_lifecycle_abi::HostStderrWriter);
            let _ignored =
                crate::cob_lifecycle_abi::HostStderrWriter.write_all(stack_text.as_bytes());
        }
        return;
    }

    let mut rendered_mods = Vec::new();
    for m in modules.iter().rev().filter(|m| m.dump_enabled) {
        let blocks = build_module_dump_blocks(m);
        rendered_mods.push(RenderedRichModuleDump {
            program_id: m.stack_frame.entry_name.clone(),
            source_file: m.stack_frame.entry_file.clone(),
            compile_time: m.compile_time.clone(),
            blocks,
        });
    }

    let full_report = format_rich_module_dump_report(reason, &stack_text, &rendered_mods);
    match dest {
        DumpDestination::Stderr | DumpDestination::Disabled => {
            let _ignored =
                crate::cob_lifecycle_abi::HostStderrWriter.write_all(full_report.as_bytes());
        }
        DumpDestination::File(path) => {
            if stacktrace_stderr_on {
                let _ignored = writeln!(crate::cob_lifecycle_abi::HostStderrWriter);
                let _ignored =
                    crate::cob_lifecycle_abi::HostStderrWriter.write_all(stack_text.as_bytes());
            }
            if crate::rt_pal::rt_fs_write(std::path::Path::new(&path), full_report.as_bytes())
                .is_ok()
            {
                let _ignored = writeln!(
                    crate::cob_lifecycle_abi::HostStderrWriter,
                    "\ndump written to {path}"
                );
            }
        }
    }
}

/// Formats and emits the `termination (signal SIGTERM)` diagnostic and optional `COB_STACKTRACE`
/// call-frame report when a sandboxed WebAssembly `CONTINUE AFTER` sleep receives `_coblang_sigterm.req`.
///
/// # Arguments
///
/// * `verb_override` - Active statement verb (`"CONTINUE AFTER"`).
#[must_use]
pub fn format_sigterm_termination_report(verb_override: &str) -> String {
    let mut frames: Vec<DumpStackFrame> = lock_m13()
        .dump_modules
        .iter()
        .map(|m| m.stack_frame.clone())
        .collect();
    if let Some(last) = frames.last_mut()
        && !verb_override.is_empty()
    {
        verb_override.clone_into(&mut last.last_verb);
    }
    let loc_prefix = frames
        .last()
        .and_then(|f| f.locations.first())
        .filter(|(_, file, line)| !file.is_empty() && *line > 0)
        .map_or_else(String::new, |(_, file, line)| format!("{file}:{line}: "));
    let (stacktrace_on, runtime_args) = with_global_runtime(|rt| {
        let st_env = rt
            .lookup_env("COB_STACKTRACE")
            .or_else(|| crate::rt_pal::rt_env_var("COB_STACKTRACE"));
        let enabled = st_env.as_deref().is_none_or(|raw| {
            !matches!(
                raw.trim().to_ascii_uppercase().as_str(),
                "0" | "N" | "NO" | "FALSE" | "OFF"
            )
        });
        (enabled, rt.args().to_vec())
    });
    let mut out = format!("\n{loc_prefix}termination (signal SIGTERM)\n\n");
    if stacktrace_on && !frames.is_empty() {
        let env_args: Vec<String> = crate::rt_pal::rt_args();
        let eff_args = if runtime_args.is_empty() {
            &env_args
        } else {
            &runtime_args
        };
        let default_started = frames.first().map_or("prog", |f| f.module_name.as_str());
        let raw_started = eff_args
            .first()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_started);
        let started_by = if raw_started.ends_with("/prog")
            || raw_started.ends_with("\\prog")
            || raw_started.ends_with("/prog.exe")
            || raw_started.ends_with("\\prog.exe")
        {
            "./prog"
        } else {
            raw_started
        };
        out.push('\n');
        out.push_str(&format_cob_stacktrace(&frames, started_by));
        for arg in eff_args.iter().skip(1) {
            out.push('\t');
            out.push_str(arg);
            out.push('\n');
        }
    }
    out
}

/// Emits [`format_sigterm_termination_report`] to `stderr` and exits with status `143` (`128 + SIGTERM`).
pub fn handle_sigterm_request_in_continue_after() {
    if crate::rt_pal::rt_env_var("COB_SIGNAL_REGIME")
        .as_deref()
        .map(str::trim)
        == Some("2")
    {
        return;
    }
    let report = format_sigterm_termination_report("CONTINUE AFTER");
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(report.as_bytes());
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    #[cfg(target_family = "wasm")]
    let sigterm_exit_code = 15;
    #[cfg(not(target_family = "wasm"))]
    let sigterm_exit_code = 143;
    crate::exit_process_flushing_coverage(sigterm_exit_code);
}

/// Builds ordered [`DumpSectionBlock`]s (`FD <name>`, `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`) for `m`,
/// suppressing subordinate children under `<NULL> address` or `<ABORTED>` groups.
///
/// # Arguments
///
/// Checks whether `item` is a subordinate member under `(parent_sec, parent_fd, parent_lvl)`.
///
/// # Arguments
///
/// * `parent_sec` - Parent item's [`DumpSectionKind`].
/// * `parent_fd` - Parent item's `FD` name.
/// * `parent_lvl` - Parent item's COBOL level number.
/// * `item` - Candidate [`RegisteredDumpItem`].
#[must_use]
fn is_subordinate_dump_item(
    parent_sec: DumpSectionKind,
    parent_fd: &str,
    parent_lvl: u8,
    item: &RegisteredDumpItem,
) -> bool {
    item.section == parent_sec
        && item.fd_name == parent_fd
        && item.level != 77
        && item.level > parent_lvl
}

/// Formats `item`'s live memory value or sets `skip_subordinate` / `abort_first_child_of` on null or unmapped pointers.
///
/// # Arguments
///
/// * `item` - Registered COBOL data item to format.
/// * `skip_subordinate` - Active subordinate-skip cursor updated in place.
/// * `abort_first_child_of` - Active first-child abort cursor updated in place.
#[must_use]
fn resolve_dump_item_formatted_value(
    item: &RegisteredDumpItem,
    skip_subordinate: &mut Option<(DumpSectionKind, String, u8)>,
    abort_first_child_of: &mut Option<(DumpSectionKind, String, u8, String)>,
) -> Option<String> {
    let is_grp = item.value_spec.is_group();
    if let Some((ab_sec, ab_fd, ab_lvl, ab_parent)) = abort_first_child_of.take()
        && is_subordinate_dump_item(ab_sec, &ab_fd, ab_lvl, item)
    {
        *skip_subordinate = Some((ab_sec, ab_fd, ab_lvl));
        return Some(format!("<ABORTED_PARENT:{ab_parent}>"));
    }
    if item.addr == 0 {
        if is_grp {
            *skip_subordinate = Some((item.section, item.fd_name.clone(), item.level));
        }
        return Some(String::from("<NULL> address"));
    }
    if !is_readable_memory_range(item.addr, item.byte_len) {
        return if is_grp {
            *abort_first_child_of = Some((
                item.section,
                item.fd_name.clone(),
                item.level,
                item.name.clone(),
            ));
            None
        } else {
            Some(String::from("<ABORTED>"))
        };
    }
    if is_grp {
        return None;
    }
    let ptr = std::ptr::with_exposed_provenance::<u8>(item.addr);
    #[expect(
        unsafe_code,
        reason = "Reads kernel-validated live storage bytes of registered COBOL data item during -fdump."
    )]
    // SAFETY: `is_readable_memory_range` verified `item.addr[..item.byte_len]` is mapped and readable.
    let slice = unsafe { core::slice::from_raw_parts(ptr, item.byte_len) };
    format_dump_typed_bytes(slice, item.value_spec)
}

/// Builds ordered [`DumpSectionBlock`]s (`FD` sections followed by `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`)
/// for `m`, probing pointer readability before dereferencing any item storage.
///
/// # Arguments
///
/// * `m` - Active [`RegisteredDumpModule`] being dumped.
fn build_module_dump_blocks(m: &RegisteredDumpModule) -> Vec<DumpSectionBlock> {
    use core::fmt::Write as _;
    let mut fd_groups: Vec<(String, Vec<DumpRichRow>)> = Vec::new();
    let mut other_sec: std::collections::BTreeMap<DumpSectionKind, Vec<DumpRichRow>> =
        std::collections::BTreeMap::new();
    let mut skip_subordinate: Option<(DumpSectionKind, String, u8)> = None;
    let mut abort_first_child_of: Option<(DumpSectionKind, String, u8, String)> = None;

    for item in &m.items {
        if let Some((sk_sec, ref sk_fd, sk_lvl)) = skip_subordinate {
            if is_subordinate_dump_item(sk_sec, sk_fd, sk_lvl, item) {
                continue;
            }
            skip_subordinate = None;
        }
        let formatted_value = resolve_dump_item_formatted_value(
            item,
            &mut skip_subordinate,
            &mut abort_first_child_of,
        );
        let row = DumpRichRow {
            level: item.level,
            name: item.name.clone(),
            is_group: item.value_spec.is_group(),
            subscripts: item.subscripts.clone(),
            formatted_value,
        };
        if item.section == DumpSectionKind::FileSection && !item.fd_name.is_empty() {
            if let Some((_, rows)) = fd_groups.iter_mut().find(|(k, _)| *k == item.fd_name) {
                rows.push(row);
            } else {
                fd_groups.push((item.fd_name.clone(), vec![row]));
            }
        } else {
            other_sec.entry(item.section).or_default().push(row);
        }
    }

    let mut blocks = Vec::new();
    for (fd_name, rows) in fd_groups {
        let is_open = m.open_fds.contains(&fd_name);
        let mut preamble = if is_open {
            String::from("   File is OPEN\n")
        } else {
            String::from("   File is CLOSED\n")
        };
        if is_open {
            let st_txt = m
                .fd_status_addrs
                .get(&fd_name)
                .copied()
                .filter(|&a| is_readable_memory_range(a, 2))
                .map_or_else(
                    || String::from("'00'"),
                    |a| {
                        let p = std::ptr::with_exposed_provenance::<u8>(a);
                        #[expect(
                            unsafe_code,
                            reason = "Reads kernel-validated 2-byte FILE STATUS variable."
                        )]
                        // SAFETY: `is_readable_memory_range(a, 2)` verified readability.
                        let sb = unsafe { core::slice::from_raw_parts(p, 2) };
                        format!("'{}'", String::from_utf8_lossy(sb))
                    },
                );
            let _ignored = writeln!(preamble, "   FILE STATUS  {st_txt}");
        }
        blocks.push(DumpSectionBlock {
            header_title: format!("FD {fd_name}"),
            preamble,
            rows,
        });
    }
    for (sec, rows) in other_sec {
        blocks.push(DumpSectionBlock {
            header_title: String::from(sec.header_title()),
            preamble: String::new(),
            rows,
        });
    }
    blocks
}

/// Checks whether runtime profiling is enabled via `COB_PROF_ENABLE` (disabled when unset).
///
/// # Arguments
///
/// * `rt` - Active [`coblang_rt_core::CobolRuntimeContext`].
#[must_use]
fn is_prof_env_enabled(rt: &coblang_rt_core::CobolRuntimeContext) -> bool {
    rt.lookup_env("COB_PROF_ENABLE").is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_uppercase().as_str(),
            "1" | "Y" | "YES" | "TRUE" | "ON"
        )
    })
}

/// Checks whether `COB_PROF_TRACE` live stack tracing is enabled.
///
/// # Arguments
///
/// * `rt` - Active [`coblang_rt_core::CobolRuntimeContext`].
#[must_use]
fn is_prof_trace_enabled(rt: &coblang_rt_core::CobolRuntimeContext) -> bool {
    rt.lookup_env("COB_PROF_TRACE").is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_uppercase().as_str(),
            "1" | "Y" | "YES" | "TRUE" | "ON"
        )
    })
}

/// Decodes a `0..=4` profiling kind code into [`coblang_rt_core::exceptions::ProfileNodeKind`].
///
/// # Arguments
///
/// * `code` - Numeric profiling kind code (`0..=4`).
#[must_use]
const fn decode_prof_kind(code: i64) -> coblang_rt_core::exceptions::ProfileNodeKind {
    use coblang_rt_core::exceptions::ProfileNodeKind;
    match code {
        0 => ProfileNodeKind::Module,
        1 => ProfileNodeKind::Entry,
        2 => ProfileNodeKind::Section,
        4 => ProfileNodeKind::Call,
        _ => ProfileNodeKind::Paragraph,
    }
}

/// Executes opcodes `0x102..=0x105` (`PROF_REGISTER`, `PROF_ENTER`, `PROF_LEAVE`, `PROF_FLUSH`).
///
/// # Arguments
///
/// * `op_code` - Profiling opcode (`0x102..=0x105`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - Tab-separated `module_id` and `source_file`.
/// * `cont_s` - Tab-separated `section_name`, `paragraph_name`, and `entry_name`.
/// * `s1` - Declaration line number.
/// * `s2` - Numeric [`coblang_rt_core::exceptions::ProfileNodeKind`] code.
/// * `s3` - Alternate-fallthrough or auto-flush flag.
fn handle_m13_prof_control_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
    s2: i64,
    s3: i64,
) -> i32 {
    use coblang_rt_core::exceptions::{ProfileFrameSpec, ProfileNodeKind};
    let (mod_id, src_file) = name_s.split_once('\t').unwrap_or((name_s, name_s));
    if op_code == 0x105 {
        lock_m13().prof_last_para_leave = None;
        return handle_m13_prof_flush_all(mod_id, src_file);
    }
    {
        let mut m13 = lock_m13();
        if m13.prof_default_stem.is_empty() && !mod_id.is_empty() {
            m13.prof_default_stem = String::from(mod_id);
            m13.prof_default_src = String::from(src_file);
        }
    }
    if op_code == 0x103 && s2 == 9 {
        lock_m13().prof_last_para_leave = None;
        with_global_runtime(|rt| {
            if is_prof_env_enabled(rt) {
                rt.exceptions_mut()
                    .profiler_mut()
                    .arm_alt_fallthrough_skip(3);
            }
        });
        return 0;
    }
    let mut parts = cont_s.splitn(3, '\t');
    let sec_name = parts.next().unwrap_or("");
    let par_name = parts.next().unwrap_or("");
    let ent_name = parts.next().unwrap_or("");
    let mut decl_u = u32::try_from(s1.max(0)).unwrap_or(0);
    let site_u = u32::try_from(line_num.max(1)).unwrap_or(1);
    let kind = decode_prof_kind(s2);
    if kind == ProfileNodeKind::Paragraph
        && par_name.starts_with("ENTRY OF SECTION ")
        && !sec_name.is_empty()
        && !sec_name.starts_with("ENTRY OF PROG ")
        && let Some(sec_line) = with_global_runtime(|rt| {
            rt.exceptions()
                .profiler()
                .section_decl_line(mod_id, sec_name)
        })
        && sec_line > 0
    {
        decl_u = sec_line;
    }
    let spec = ProfileFrameSpec {
        module_id: mod_id,
        section_name: sec_name,
        paragraph_name: par_name,
        entry_name: ent_name,
        source_file: src_file,
        line: decl_u,
        kind,
    };

    match op_code {
        0x102 => with_global_runtime(|rt| {
            if !is_prof_env_enabled(rt) {
                return 0;
            }
            let fid = rt.exceptions_mut().profiler_mut().register_full_frame(spec);
            i32::try_from(fid.as_u32()).unwrap_or(0)
        }),
        0x103 => handle_m13_prof_enter_op(spec, src_file, site_u, s3),
        _ => {
            let prev_para = {
                let mut m13 = lock_m13();
                m13.prof_last_para_leave.take()
            };
            if kind == ProfileNodeKind::Module
                && s3 == 3
                && !with_global_runtime(|rt| {
                    rt.exceptions()
                        .profiler()
                        .top_frame_kind_and_module()
                        .is_some_and(|(k, m)| m == mod_id && k != ProfileNodeKind::Call)
                })
            {
                return 0;
            }
            if kind == ProfileNodeKind::Module
                && (s3 == 1 || s3 == 3)
                && prev_para
                    .as_ref()
                    .is_some_and(|(m, ln)| m == mod_id && *ln == line_num)
                && with_global_runtime(|rt| {
                    rt.exceptions()
                        .profiler()
                        .top_frame_kind_and_module()
                        .is_some_and(|(k, m)| m == mod_id && k != ProfileNodeKind::Module)
                })
            {
                return 0;
            }
            let rc = handle_m13_prof_leave_op(spec, mod_id, src_file, s3 == 1 || s3 == 3);
            if kind == ProfileNodeKind::Paragraph && s3 == 0 {
                lock_m13().prof_last_para_leave = Some((String::from(mod_id), line_num));
            }
            rc
        }
    }
}

/// Handles profiling frame-enter opcode `0x103`.
///
/// # Arguments
///
/// * `spec` - Decoded [`coblang_rt_core::exceptions::ProfileFrameSpec`].
/// * `src_file` - Call-site source filename.
/// * `site_u` - 1-based call-site line number.
/// * `s3` - Alternate-fallthrough skip flag (`1` when fallthrough).
fn handle_m13_prof_enter_op(
    spec: coblang_rt_core::exceptions::ProfileFrameSpec<'_>,
    src_file: &str,
    site_u: u32,
    s3: i64,
) -> i32 {
    use coblang_rt_core::exceptions::ProfileNodeKind;
    let kind = spec.kind;
    lock_m13().prof_last_para_leave = None;
    let (ovf_err, trace_line) = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return (None, None);
        }
        if s3 == 1
            && rt
                .exceptions_mut()
                .profiler_mut()
                .consume_alt_fallthrough_skip()
        {
            return (None, None);
        }
        if let Some(md) = rt
            .lookup_env("COB_PROF_MAX_DEPTH")
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            rt.exceptions_mut().profiler_mut().set_max_depth(md);
        }
        let want_live = is_prof_trace_enabled(rt);
        let p = rt.exceptions_mut().profiler_mut();
        let fid = p.register_full_frame(spec);
        if matches!(kind, ProfileNodeKind::Section | ProfileNodeKind::Entry) {
            p.record_hit(fid);
            return (None, None);
        }
        let res = p.enter_frame_tick(fid, src_file, site_u);
        let tl = if res.is_ok() && want_live {
            p.format_stack_trace_line("ENTER")
        } else {
            None
        };
        (res.err(), tl)
    });
    if let Some(warn_msg) = ovf_err {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(warn_msg.as_bytes());
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    } else if let Some(tl) = trace_line {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(tl.as_bytes());
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    }
    0
}

/// Unwinds all remaining active `-fprof` frames (`0x105`) and writes the CSV report.
///
/// # Arguments
///
/// * `mod_id` - Default module stem.
/// * `src_file` - Source filename for `$f` substitution.
fn handle_m13_prof_flush_all(mod_id: &str, src_file: &str) -> i32 {
    let exit_traces = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return Vec::new();
        }
        let want_live = is_prof_trace_enabled(rt);
        let p = rt.exceptions_mut().profiler_mut();
        let mut traces = Vec::new();
        loop {
            let cur_tl = if want_live {
                p.format_stack_trace_line("EXIT")
            } else {
                None
            };
            if !p.pop_top_frame_tick() {
                break;
            }
            if let Some(tl) = cur_tl {
                traces.push(tl);
            }
        }
        traces
    });
    for tl in exit_traces {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(tl.as_bytes());
    }
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    flush_prof_csv_report(mod_id, src_file);
    0
}

/// Pops active `-fprof` frames up to `spec` (`0x104`), flushing CSV if the root module exited.
///
/// # Arguments
///
/// * `spec` - Exiting [`coblang_rt_core::exceptions::ProfileFrameSpec`].
/// * `mod_id` - Default module stem.
/// * `src_file` - Source filename.
/// * `auto_flush` - Whether root exit triggers CSV emission.
fn handle_m13_prof_leave_op(
    spec: coblang_rt_core::exceptions::ProfileFrameSpec<'_>,
    mod_id: &str,
    src_file: &str,
    auto_flush: bool,
) -> i32 {
    let (trace_lines, should_flush) = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return (Vec::new(), false);
        }
        let want_live = is_prof_trace_enabled(rt);
        let p = rt.exceptions_mut().profiler_mut();
        let fid = p.register_full_frame(spec);
        let mut traces = Vec::new();
        loop {
            let top_matches = p.top_frame_id() == Some(fid);
            let cur_tl = if want_live {
                p.format_stack_trace_line("EXIT")
            } else {
                None
            };
            if !p.pop_top_frame_tick() {
                break;
            }
            if let Some(tl) = cur_tl {
                traces.push(tl);
            }
            if top_matches {
                break;
            }
        }
        let empty_after = p.format_stack_trace_line("EXIT").is_none();
        (traces, auto_flush && empty_after && p.can_emit_csv())
    });
    for tl in trace_lines {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(tl.as_bytes());
    }
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    if should_flush && !crate::is_run_unit_initialized() {
        flush_prof_csv_report(mod_id, src_file);
    }
    0
}

/// Expands `COB_PROF_FILE` (`$$`, `$b`, `$f`) and writes the formatted `-fprof` CSV report.
///
/// # Arguments
///
/// * `default_stem` - Fallback module stem if `argv[0]` is unavailable.
/// * `src_file` - Source filename substituted for `$f`.
fn flush_prof_csv_report(default_stem: &str, src_file: &str) {
    let arg0_opt = crate::rt_pal::rt_args()
        .into_iter()
        .next()
        .and_then(|a| {
            std::path::Path::new(&a)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        })
        .filter(|s| !s.is_empty());
    let arg0_stem = arg0_opt.as_deref().unwrap_or(default_stem);
    let (csv_opt, out_path) = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return (None, String::new());
        }
        let raw_file = rt
            .lookup_env("COB_PROF_FILE")
            .filter(|s| !s.trim().is_empty());
        let path = raw_file.map_or_else(
            || format!("{arg0_stem}.csv"),
            |c| {
                let expanded = c
                    .trim()
                    .replace("$$", "123456")
                    .replace("$b", arg0_stem)
                    .replace("$f", src_file);
                if std::path::Path::new(&expanded)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
                {
                    expanded
                } else {
                    format!("{expanded}.csv")
                }
            },
        );
        let fmt_env = rt.lookup_env("COB_PROF_FORMAT");
        let csv = rt.exceptions().profiler().can_emit_csv().then(|| {
            rt.exceptions()
                .profiler()
                .render_csv_formatted(fmt_env.as_deref(), 123_456)
        });
        if csv.is_some() {
            *rt.exceptions_mut().profiler_mut() =
                coblang_rt_core::exceptions::RuntimeProfiler::new();
        }
        (csv, path)
    });
    if let Some(csv_body) = csv_opt
        && crate::rt_pal::rt_fs_write(std::path::Path::new(&out_path), csv_body.as_bytes()).is_ok()
    {
        let _ignored = writeln!(
            crate::cob_lifecycle_abi::HostStderrWriter,
            "File {out_path} generated"
        );
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    }
}

/// Executes opcodes `0x106` (`READY/RESET TRACE`) and `0x107` (`TRACE_EVENT`).
///
/// # Arguments
///
/// * `op_code` - Trace opcode (`0x106` or `0x107`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - Tab-separated `source_file` and `module_id`.
/// * `cont_s` - Traced section, paragraph, entry, or statement label.
/// * `s1` - Toggle mode (`0x106`) or [`coblang_rt_core::exceptions::TraceItemKind`] code (`0x107`).
fn handle_m13_trace_control_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
) -> i32 {
    use coblang_rt_core::exceptions::TraceItemKind;
    if op_code == 0x106 {
        with_global_runtime(|rt| match s1 {
            1 => rt.exceptions_mut().trace_mut().ready_trace(),
            0 => rt.exceptions_mut().trace_mut().reset_trace(),
            _ => {
                if let Some(v) = rt.lookup_env("COB_SET_TRACE")
                    && matches!(
                        v.trim().to_ascii_uppercase().as_str(),
                        "Y" | "YES" | "1" | "TRUE"
                    )
                {
                    rt.exceptions_mut().trace_mut().ready_trace();
                }
            }
        });
        return 0;
    }
    let (src_file, mod_id) = name_s.split_once('\t').unwrap_or((name_s, cont_s));
    let kind = match s1 {
        0 => TraceItemKind::Entry,
        1 => TraceItemKind::Section,
        2 => TraceItemKind::Paragraph,
        4 => TraceItemKind::Exit,
        _ => TraceItemKind::Statement,
    };
    let line_u = u32::try_from(line_num.max(0)).unwrap_or(0);
    let (formatted_opt, trace_file_opt) = with_global_runtime(|rt| {
        let tf = rt
            .lookup_env("COB_TRACE_FILE")
            .or_else(|| rt.lookup_env("COB_TRACE_FILENAME"));
        let fmt = rt
            .exceptions_mut()
            .trace_mut()
            .format_event(src_file, mod_id, kind, cont_s, line_u);
        (fmt, tf)
    });
    if let Some(text) = formatted_opt {
        if let Some(path) = trace_file_opt.filter(|p| !p.trim().is_empty()) {
            let _ignored =
                crate::rt_pal::rt_fs_append(std::path::Path::new(path.trim()), text.as_bytes());
        } else {
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(text.as_bytes());
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        }
    }
    0
}

/// Opens a new recursive invocation save frame for a `RECURSIVE` program or `FUNCTION-ID` unit.
#[expect(
    unsafe_code,
    reason = "Audited clean-room recursive frame prologue C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_rec_frame_begin() -> i32 {
    let saved_dec_stack = with_global_runtime(|rt| std::mem::take(rt.decimal_stack_mut()));
    lock_m13().recursive_frames.push(RecursiveSaveFrame {
        slots: Vec::new(),
        saved_dec_stack,
    });
    0
}

/// Snapshots `(ptr, len)` into the active recursive save frame so outer `LOCAL-STORAGE`,
/// `LINKAGE` base pointers, and `PERFORM` stacks are restored on recursive return.
///
/// # Arguments
///
/// * `ptr` - Mutable storage global address.
/// * `len` - Byte size of `ptr`.
///
/// # Safety
///
/// When `len > 0` and `!ptr.is_null()`, `ptr` must reference `len` readable/writable static bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room recursive slot snapshot C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_rec_frame_save(ptr: *mut u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: Validated non-null `ptr` and `len > 0` above; caller passes static storage buffer.
    let snapshot = unsafe { core::slice::from_raw_parts(ptr.cast_const(), len) }.to_vec();
    let slot = SavedMemorySlot {
        addr: ptr.expose_provenance(),
        bytes: snapshot,
    };
    if let Some(frame) = lock_m13().recursive_frames.last_mut() {
        frame.slots.push(slot);
    }
    0
}

/// Pops the active recursive save frame and restores all saved static buffers in reverse order.
///
/// # Safety
///
/// Every address previously passed to [`coblang_rt_m13_rec_frame_save`] in the matching frame
/// must remain a valid static/module global of the recorded length.
#[expect(
    unsafe_code,
    reason = "Audited clean-room recursive frame restore C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_rec_frame_restore() -> i32 {
    let popped = lock_m13().recursive_frames.pop();
    let Some(frame) = popped else {
        return 0;
    };
    for slot in frame.slots.into_iter().rev() {
        let ptr = std::ptr::with_exposed_provenance_mut::<u8>(slot.addr);
        // SAFETY: Restores module-global static storage buffer recorded in `coblang_rt_m13_rec_frame_save`.
        let dst = unsafe { core::slice::from_raw_parts_mut(ptr, slot.bytes.len()) };
        dst.copy_from_slice(&slot.bytes);
    }
    with_global_runtime(|rt| *rt.decimal_stack_mut() = frame.saved_dec_stack);
    0
}

/// Writes the accumulated `-fprof` CSV report (`<COB_PROF_FILE>.csv` or `<prog>.csv`) and prints `File ... generated`.
///
/// # Arguments
///
/// * `default_stem_ptr` - UTF-8 default program stem bytes (e.g. `"prog"`).
/// * `default_stem_len` - Byte length of `default_stem_ptr`.
///
/// # Safety
///
/// Non-zero `(default_stem_ptr, default_stem_len)` must reference readable UTF-8 bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `-fprof` CSV flush C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_prof_flush(
    default_stem_ptr: *const u8,
    default_stem_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(stem_b) = (unsafe {
        read_raw_slice(
            default_stem_ptr,
            default_stem_len,
            "coblang_rt_m13_prof_flush",
            "stem",
        )
    }) else {
        return -1;
    };
    let stem = String::from_utf8_lossy(stem_b);
    handle_m13_prof_flush_all(&stem, &stem)
}
