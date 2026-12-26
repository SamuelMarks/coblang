//! ISO/IEC 1989:2023 `EC-*` exception hierarchy, `>>TURN` mask state, declarative guard,
//! `RESUME` continuation target, and NIST CCVS-85 `DEBUG-ITEM` special-register state (`Milestone M13`).

/// Submodule `ec_taxonomy` of `exceptions`.
mod ec_taxonomy;
/// Submodule `profiler_report` of `exceptions`.
mod profiler_report;
/// Submodule `profiler_report_part2` of `exceptions`.
mod profiler_report_part2;
/// Submodule `runtime_state` of `exceptions`.
mod runtime_state;
/// Submodule `variable_dump` of `exceptions`.
mod variable_dump;

pub use self::ec_taxonomy::{
    DEBUG_ITEM_HEADER_LEN, EXCEPTION_CATALOG_LEN, ExceptionCategory, ExceptionCode, ExceptionLevel,
    ExceptionSeverity, ExceptionSpec, SizeOverflowCause,
};
pub use self::profiler_report::{
    DumpRichRow, DumpSectionBlock, DumpStackFrame, DumpValueSpec, MEMORY_CHECK_CANARY,
    ProfileFrameSpec, ProfileNodeKind, RenderedModuleDump, RenderedRichModuleDump,
    format_cob_stacktrace, format_dump_section_block, format_dump_typed_bytes,
    format_gnu_dump_alphanumeric, format_module_dump_report, format_rich_module_dump_report,
    verify_memory_canary,
};
pub use self::profiler_report_part2::{
    DEFAULT_PROF_CSV_FORMAT, DEFAULT_PROF_MAX_DEPTH, PROF_VIRTUAL_TICK_NS, ProfileEnterOutcome,
    ProfileFrameMeta,
};
pub use self::runtime_state::{EXCEPTION_CATALOG, TurnCheckingMode};
pub use self::variable_dump::{
    DebugRuntimeSwitch, DebugTriggerKind, DeclarativeGuardState, DumpDestination, DumpItemRow,
    DumpSectionKind, ExceptionRecord, ProgramDebugMode, ResumeTarget, TraceItemKind,
    format_dump_raw_bytes, format_dump_section, parse_cob_set_debug, resolve_dump_destination,
};

/// Per-run-unit ISO 2023 exception mask, `>>PUSH`/`>>POP TURN` stack, last-exception snapshot,
/// `RESUME` target, and declarative re-entrancy guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRuntimeState {
    /// 192-bit `[u64; 3]` bitmap indexed by `ExceptionCode::to_abi_id()` (`1` = checking enabled).
    enabled_bits: [u64; 3],
    /// 192-bit `[u64; 3]` bitmap indexed by `ExceptionCode::to_abi_id()` (`1` = `WITH LOCATION` enabled).
    location_bits: [u64; 3],
    /// Saved `(enabled_bits, location_bits)` snapshots pushed via `>>PUSH TURN` or call frames.
    turn_stack: Vec<([u64; 3], [u64; 3])>,
    /// Most recently raised exception record (`None` when clear / `SET LAST EXCEPTION TO OFF`).
    last_record: Option<ExceptionRecord>,
    /// Two-character ASCII `FILE STATUS` associated with the most recent I/O exception (`*b"00"` otherwise).
    last_io_status: [u8; 2],
    /// Re-entrancy state preventing recursive `USE` declarative loops.
    declarative_guard: DeclarativeGuardState,
    /// Pending continuation target chosen by `RESUME` inside the active declarative.
    resume_target: ResumeTarget,
    /// Run-unit `READY TRACE` / `RESET TRACE` state and source/module cursor.
    trace: RuntimeTraceTracker,
    /// Run-unit `-fprof` paragraph/section/module execution profiler.
    profiler: RuntimeProfiler,
}

/// NIST CCVS-85 `DEBUG-ITEM` special register state (`ANSI X3.23-1985` Debug Module).
///
/// Fixed layout prefix (`56` bytes before variable `DEBUG-CONTENTS`):
/// - `DEBUG-LINE` (`PIC X(6)`)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-NAME` (`PIC X(30)`)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-SUB-1` (`PIC S9999 SIGN IS LEADING SEPARATE` — 5 bytes)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-SUB-2` (`PIC S9999 SIGN IS LEADING SEPARATE` — 5 bytes)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-SUB-3` (`PIC S9999 SIGN IS LEADING SEPARATE` — 5 bytes)
/// - `FILLER` (`PIC X VALUE SPACE`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugItemState {
    /// `DEBUG-LINE` (`PIC X(6)`).
    pub debug_line: [u8; 6],
    /// `DEBUG-NAME` (`PIC X(30)`).
    pub debug_name: [u8; 30],
    /// Up to three signed 4-digit subscripts (`DEBUG-SUB-1..3`, `None` -> spaces).
    pub debug_subs: [Option<i16>; 3],
    /// Variable-length `DEBUG-CONTENTS` payload bytes.
    pub debug_contents: Vec<u8>,
    /// Runtime activation switch controlled by `COB_SET_DEBUG`.
    runtime_switch: DebugRuntimeSwitch,
}

/// Run-unit `READY TRACE` / `RESET TRACE` state and last-emitted source/program cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeTraceTracker {
    /// Whether `READY TRACE` (or `COB_SET_TRACE=Y`) is currently active.
    active: bool,
    /// Last source file header printed (`Source: '<file>'`).
    last_source: String,
    /// Last `Program-Id:` header printed.
    last_module: String,
    /// Last active 1-based line number recorded per `Program-Id` (`-ftrace` `Entry:`/`Exit:` carryover).
    module_lines: std::collections::BTreeMap<String, u32>,
}

/// Strongly-typed identifier of a registered paragraph/section/module profiling frame (`-fprof`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileFrameId(u32);

/// Run-unit `-fprof` execution profiler tracking call counts, stack depth overflow, and CSV output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeProfiler {
    /// Registered frame metadata table indexed by [`ProfileFrameId`].
    frames: Vec<ProfileFrameMeta>,
    /// First-entry order of `module_id`s (reversed on CSV render to match `GnuCOBOL` module list order).
    module_order: Vec<String>,
    /// Active call stack of `(frame_id, enter_ns)` pairs.
    active_stack: Vec<(ProfileFrameId, u64)>,
    /// Monotonic deterministic virtual clock in nanoseconds.
    virtual_clock_ns: u64,
    /// Maximum allowed `active_stack` depth (`COB_PROF_MAX_DEPTH`).
    max_depth: usize,
    /// Set to `true` once stack overflow aborts profiling for the remainder of the run unit.
    aborted_on_overflow: bool,
    /// Remaining `ALT_ENTRY` enter hooks to skip when sequential fallthrough crosses an `ENTRY` statement.
    alt_fallthrough_skip: u8,
    /// Deferred implicit `MODULE -> EXIT\n` trace line prepended to the next `"ENTER"` trace output.
    pending_enter_prefix: String,
}

/// Unit tests for `exceptions`.
#[cfg(test)]
mod tests;
