//! Audited clean-room C-ABI entrypoints for Milestone M13 (`>>TURN`, `SET LAST EXCEPTION TO OFF`,
//! `RAISE`, `RESUME`, `DECLARATIVES` `USE AFTER EXCEPTION` specificity & re-entrancy dispatch,
//! recursive `FUNCTION-ID`/`PROGRAM-ID` frame snapshots, and NIST CCVS-85 `DB` `DEBUG-ITEM` hooks).

/// Submodule `dump_and_prof_abi` of `m13_abi`.
mod dump_and_prof_abi;

/// Submodule `dump_and_prof_abi_part2` of `m13_abi`.
mod dump_and_prof_abi_part2;

/// Submodule `ec_and_debug_abi` of `m13_abi`.
mod ec_and_debug_abi;

use coblang_rt_core::exceptions::{DumpSectionKind, DumpStackFrame, DumpValueSpec, ExceptionCode};

use std::sync::atomic::AtomicBool;

pub use self::dump_and_prof_abi::{
    emit_runtime_abort_dump, format_sigterm_termination_report,
    handle_sigterm_request_in_continue_after, is_readable_memory_range,
    is_readable_wasm_linear_range, is_win32_mbi_readable,
};

pub use self::dump_and_prof_abi_part2::{
    coblang_rt_m13_prof_flush, coblang_rt_m13_rec_frame_begin, coblang_rt_m13_rec_frame_restore,
    coblang_rt_m13_rec_frame_save,
};

pub use self::ec_and_debug_abi::{
    coblang_rt_m13_check_fatal_unhandled, coblang_rt_m13_clear_last_exception,
    coblang_rt_m13_debug_prepare, coblang_rt_m13_debug_set_suppress, coblang_rt_m13_enter_decl,
    coblang_rt_m13_finish_decl, coblang_rt_m13_last_exception_off, coblang_rt_m13_match_ec,
    coblang_rt_m13_propagate_raising, coblang_rt_m13_raise, coblang_rt_m13_set_resume,
    coblang_rt_m13_set_stmt_loc, coblang_rt_m13_set_turn, coblang_rt_m13_take_pending_ec,
    coblang_rt_m13_unhandled_ec, current_armed_source_and_line, flush_prof_on_run_unit_exit,
    is_gnu_debug_numeric_check_enabled, note_io_exception, note_runtime_exception,
    record_io_exception_status, reset_m13_state, stage_turn_file_scope,
};

/// Fast relaxed flag tracking whether [`M13ProcessState::armed_stmt_location`] or `armed_stmt_verb` is currently non-empty.
static STMT_LOC_ARMED: AtomicBool = AtomicBool::new(false);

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
