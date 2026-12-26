//! Deterministic, copy-on-write checkpointing COBOL HIR execution and step-debugging machine
//! (`#![forbid(unsafe_code)]`) backed by flat storage slabs (`WORKING-STORAGE`, `LOCAL-STORAGE`,
//! `LINKAGE`) and pure-Rust workspace crates `coblang-decimal`, `coblang-pic`,
//! `coblang-intrinsics`, `coblang-rt-core`, and `coblang-xml-json`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `bytecode_compiler` of `hir_debugger`.
mod bytecode_compiler;
/// Submodule `vm_and_checkpoints` of `hir_debugger`.
mod vm_and_checkpoints;
/// Submodule `watch_and_verbs` of `hir_debugger`.
mod watch_and_verbs;

use crate::ir_showcase::{LineCorrelation, ProgramSlabPlan};
use coblang_common::{Dialect, LineNumber, ProcedureId, SymbolId};
use coblang_decimal::PackedSignPolicy;
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    HirAdvancing, HirCondition, HirDisplayDevice, HirDivideRemainderSpec, HirExpr, HirInspectSpec,
    HirJsonGenerateStmt, HirPlace, HirRounding, HirSortTableSpec, HirStringSpec, HirUnstringSpec,
};
use coblang_pic::{InspectMatchKind, MoveFieldDesc};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub use self::bytecode_compiler::{compile_cobol_showcase, run_hir_program_to_completion};

/// Default deterministic instruction fuel ceiling (`1,000,000` VM steps).
pub const DEFAULT_MAX_DEBUG_STEPS: u64 = 1_000_000;

/// Periodic copy-on-write state checkpoint interval (`512` VM steps).
pub const CHECKPOINT_INTERVAL_STEPS: u64 = 512;

/// Debugger breakpoint targeting either a 1-based COBOL source line or a paragraph/section symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Breakpoint {
    /// Pause execution before running a statement on this 1-based COBOL source line.
    Line(LineNumber),
    /// Pause execution upon entering the paragraph or section identified by [`SymbolId`].
    Paragraph(SymbolId),
}

/// Interactive step-debugger command dispatched against an [`HirDebugSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugAction {
    /// Reset execution to step `0` (paused at the first executable COBOL statement).
    Start,
    /// Resume execution until a breakpoint triggers, the program terminates, or `max_steps` trips.
    Continue,
    /// Execute a single COBOL statement, stepping into any `PERFORM` target paragraph.
    StepInto,
    /// Execute the current COBOL statement, stepping across an entire `PERFORM ... THRU` call.
    StepOver,
    /// Finish the currently active `PERFORM` frame and pause at its caller's next statement.
    StepOut,
    /// Replay deterministically from the nearest preceding `512`-step checkpoint to the prior statement.
    StepBack,
    /// Replace the active breakpoint set without mutating execution state.
    SyncBreakpoints(Vec<Breakpoint>),
}

/// Reason why [`HirDebugSession::apply`] paused or completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugStopReason {
    /// Session initialized or reset at the entry statement (`step 0`).
    PausedAtEntry,
    /// Completed a single `StepInto`, `StepOver`, `StepOut`, or `StepBack` transition.
    Step,
    /// Hit an active line breakpoint (`Breakpoint::Line`).
    BreakpointLine(LineNumber),
    /// Hit an active paragraph/section entry breakpoint (`Breakpoint::Paragraph`).
    BreakpointParagraph(String),
    /// Program reached `STOP RUN`, `GOBACK`, or the end of `PROCEDURE DIVISION`.
    Halted,
    /// Active breakpoint table was updated via [`DebugAction::SyncBreakpoints`].
    BreakpointsSynced,
}

/// Live Data Division watch variable formatted with `coblang-pic` display, numeric, and hex views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchVariable {
    /// Canonical COBOL identifier (`"WS-TOTAL"`, `"FILLER"`, etc.).
    pub name: String,
    /// COBOL level number (`1..=49`, `66`, `77`).
    pub level: u8,
    /// Tree nesting depth (`0` for root `01`/`77` items, `1+` for subordinate group children).
    pub depth: usize,
    /// Backing storage section label (`"WORKING-STORAGE"`, `"LOCAL-STORAGE"`, `"LINKAGE"`).
    pub section: &'static str,
    /// Combined `USAGE` and `PICTURE` summary (e.g. `"COMP-3 S9(5)V9(2)"`).
    pub pic_and_usage: String,
    /// Byte offset inside the backing section slab.
    pub byte_offset: usize,
    /// Total storage byte size.
    pub byte_size: usize,
    /// `coblang-pic`-formatted human-readable display string.
    pub display_value: String,
    /// Exact decoded decimal string when numeric or numeric-edited (`None` for group/alphanumeric).
    pub numeric_value: Option<String>,
    /// Space-separated uppercase hexadecimal storage bytes (e.g. `"00 12 34 5C"`).
    pub raw_hex: String,
}

/// Active `PERFORM` invocation frame reported on the debugger call stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerformStackFrame {
    /// Entry paragraph or section name of the `PERFORM` invocation.
    pub paragraph: String,
    /// Inclusive `THRU` end paragraph name (identical to `paragraph` for single-paragraph `PERFORM`).
    pub thru_paragraph: String,
    /// 1-based COBOL source line of the `PERFORM` statement that pushed this frame.
    pub call_site_line: LineNumber,
    /// 1-based COBOL source line of the target paragraph header.
    pub target_line: LineNumber,
}

/// Complete observable state snapshot returned after every [`HirDebugSession`] action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebuggerSnapshot {
    /// Session handle identifier.
    pub session_id: u64,
    /// Total executed low-level VM instructions.
    pub step_count: u64,
    /// Total executed user-visible COBOL statements.
    pub statement_steps: u64,
    /// Number of retained copy-on-write state checkpoints (`>= 1`).
    pub checkpoint_count: usize,
    /// `true` once the COBOL program has terminated.
    pub halted: bool,
    /// Classification of why execution paused.
    pub stop_reason: DebugStopReason,
    /// Current `RETURN-CODE` special-register integer (`0` by default).
    pub return_code: i32,
    /// Active 1-based COBOL source line (`None` when empty).
    pub current_line: Option<LineNumber>,
    /// Active paragraph or section name (`None` when in unnamed entry statements).
    pub current_paragraph: Option<String>,
    /// Correlated `(sourceLine, mlirRange, llvmRange, asmRange)` entry for `current_line`.
    pub active_correlation: Option<LineCorrelation>,
    /// Active `PERFORM` call stack frames from outermost to innermost.
    pub call_stack: Vec<PerformStackFrame>,
    /// Hierarchical Data Division watch items with live `coblang-pic` and hex values.
    pub watches: Vec<WatchVariable>,
    /// Accumulated `DISPLAY` standard output text.
    pub stdout: String,
    /// Accumulated `DISPLAY UPON SYSERR` standard error text.
    pub stderr: String,
}

/// Summary report returned by one-shot deterministic execution ([`run_hir_program_to_completion`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CobolExecutionReport {
    /// Final `RETURN-CODE` (`i32`).
    pub return_code: i32,
    /// Captured `DISPLAY` `stdout` text.
    pub stdout: String,
    /// Captured `DISPLAY UPON SYSERR` `stderr` text.
    pub stderr: String,
    /// Total VM steps executed.
    pub executed_steps: u64,
    /// Final live Data Division watch snapshot at termination.
    pub watches: Vec<WatchVariable>,
}

/// Active `PERFORM` frame on the VM runtime stack.
#[derive(Debug, Clone)]
struct RuntimePerformFrame {
    /// Inclusive `THRU` terminating `ProcedureId`.
    end_proc: ProcedureId,
    /// PC to resume once `end_proc` finishes.
    return_pc: usize,
    /// Public stack frame metadata for [`DebuggerSnapshot::call_stack`].
    meta: PerformStackFrame,
}

/// Copy-on-write VM state snapshot stored every `512` steps (and at step `0`).
#[derive(Debug, Clone)]
struct VmState {
    /// Current instruction counter inside `HirDebugSession::insns`.
    pc: usize,
    /// Total executed VM instructions (checked against `max_steps`).
    step_count: u64,
    /// Total completed user-visible COBOL statements.
    user_steps: u64,
    /// Whether program termination has occurred.
    halted: bool,
    /// Current `RETURN-CODE` register.
    return_code: i32,
    /// Copy-on-write `WORKING-STORAGE` slab.
    working_slab: Arc<Vec<u8>>,
    /// Copy-on-write `LOCAL-STORAGE` slab.
    local_slab: Arc<Vec<u8>>,
    /// Copy-on-write `LINKAGE` slab.
    linkage_slab: Arc<Vec<u8>>,
    /// Captured `DISPLAY` standard output.
    stdout: String,
    /// Captured `DISPLAY UPON SYSERR` standard error.
    stderr: String,
    /// Active `PERFORM` call stack.
    perform_stack: Vec<RuntimePerformFrame>,
    /// Active `ALTER` paragraph jump overrides.
    alter_overrides: BTreeMap<ProcedureId, ProcedureId>,
    /// Bitmask of `SWITCH-0..36` states.
    switch_bits: u64,
    /// Most recently entered paragraph or section `ProcedureId` (for `ALTER` overrides).
    current_proc_id: Option<ProcedureId>,
    /// Most recently entered paragraph or section name.
    current_paragraph: Option<String>,
}

/// Flattened single-statement payload inside [`DebugInsn::ExecStmt`].
#[derive(Debug, Clone)]
enum FlattenedStmt {
    /// `MOVE src TO dst`.
    Move {
        /// Source expression.
        src: HirExpr,
        /// Destination storage place.
        dst: HirPlace,
    },
    /// `COMPUTE` / `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE` assignment.
    AssignArith {
        /// Target places and rounding modes.
        targets: Vec<(HirPlace, HirRounding)>,
        /// Evaluated arithmetic expression.
        expr: HirExpr,
        /// Whether `ON SIZE ERROR` / `NOT ON SIZE ERROR` clauses are attached.
        has_handler: bool,
        /// Branch label on size error.
        on_size_label: usize,
        /// Branch label when no size error occurred.
        not_on_size_label: usize,
    },
    /// `DIVIDE ... GIVING ... REMAINDER ...`.
    DivideRem {
        /// Full divide-remainder specification.
        spec: Box<HirDivideRemainderSpec>,
        /// Whether `ON SIZE ERROR` / `NOT ON SIZE ERROR` clauses are attached.
        has_handler: bool,
        /// Branch label on size error.
        on_size_label: usize,
        /// Branch label when no size error occurred.
        not_on_size_label: usize,
    },
    /// `DISPLAY` output emission.
    Display {
        /// Displayed expressions.
        operands: Vec<HirExpr>,
        /// Target output device (`Stdout`, `Stderr`, etc.).
        device: HirDisplayDevice,
        /// Line advancing mode (`AdvanceLine` vs `NoAdvancing`).
        advancing: HirAdvancing,
    },
    /// `INITIALIZE` target reset.
    Initialize {
        /// Target places to reset.
        targets: Vec<HirPlace>,
    },
    /// `STRING ... INTO ...`.
    StringConcat {
        /// Full `STRING` specification.
        spec: Box<HirStringSpec>,
        /// Target label on overflow.
        overflow_label: usize,
        /// Target label on normal completion.
        not_overflow_label: usize,
    },
    /// `UNSTRING ... INTO ...`.
    UnstringSplit {
        /// Full `UNSTRING` specification.
        spec: Box<HirUnstringSpec>,
        /// Target label on overflow.
        overflow_label: usize,
        /// Target label on normal completion.
        not_overflow_label: usize,
    },
    /// `INSPECT ... TALLYING / REPLACING / CONVERTING`.
    InspectScan {
        /// Full `INSPECT` specification.
        spec: Box<HirInspectSpec>,
    },
    /// `JSON GENERATE dst FROM src`.
    JsonGen {
        /// Full `JSON GENERATE` specification.
        spec: Box<HirJsonGenerateStmt>,
        /// Target label on buffer overflow / exception.
        exc_label: usize,
        /// Target label on clean completion.
        not_exc_label: usize,
    },
    /// Out-of-line `PERFORM start_proc ..= end_proc`.
    PerformCall {
        /// Start `ProcedureId`.
        start_proc: ProcedureId,
        /// Inclusive end `ProcedureId`.
        end_proc: ProcedureId,
        /// 1-based call-site source line.
        call_line: LineNumber,
    },
    /// User-visible `IF` or `PERFORM WITH TEST BEFORE` condition branch.
    BranchCond {
        /// Evaluated boolean condition.
        cond: HirCondition,
        /// Target label when `cond == jump_when`.
        target_label: usize,
        /// Boolean polarity triggering the jump (`false` for `IF`, `true` for `PERFORM UNTIL`).
        jump_when: bool,
    },
    /// `GO TO` unconditional or `DEPENDING ON` jump.
    GotoProc {
        /// Candidate target `ProcedureId`s.
        targets: Vec<ProcedureId>,
        /// Optional 1-based selector expression.
        depending_on: Option<HirExpr>,
    },
    /// `ALTER p1 TO PROCEED TO p2`.
    AlterProc {
        /// `(source_para, new_target_para)` pairs.
        pairs: Vec<(ProcedureId, ProcedureId)>,
    },
    /// `SET switch-n TO ON / OFF`.
    SetSwitchState {
        /// Zero-based switch index (`0..=36`).
        switch_index: u8,
        /// `true` for `ON`, `false` for `OFF`.
        turn_on: bool,
    },
    /// In-memory `SORT table-name`.
    SortTableInMem {
        /// Table sort specification.
        spec: Box<HirSortTableSpec>,
    },
    /// `STOP RUN` / `GOBACK` / `EXIT PROGRAM`.
    Terminate {
        /// Optional return-code expression.
        code: Option<HirExpr>,
    },
    /// Preserved no-op statement for unsupported host-only file/screen I/O inside pure browser sandbox.
    NoopStmt,
}

/// Linear VM instruction compiled from a `HirProgram`.
#[derive(Debug, Clone)]
enum DebugInsn {
    /// Paragraph or section header marker.
    ParagraphEntry {
        /// Owning `ProcedureId`.
        proc_id: ProcedureId,
        /// Paragraph `SymbolId` matched against [`Breakpoint::Paragraph`].
        name_sym: SymbolId,
        /// Canonical paragraph/section name string.
        name_text: String,
        /// 1-based header line number.
        line: LineNumber,
    },
    /// End-of-paragraph `PERFORM ... THRU` return check.
    ParagraphReturnCheck {
        /// Completed paragraph `ProcedureId`.
        proc_id: ProcedureId,
        /// 1-based paragraph line number.
        line: LineNumber,
    },
    /// User-pausable COBOL executable statement.
    ExecStmt {
        /// Lowered statement operation.
        stmt: Box<FlattenedStmt>,
        /// 1-based statement source line.
        line: LineNumber,
    },
    /// Internal unconditional control-flow jump.
    InternalJump {
        /// Destination label ID in `HirDebugSession::label_pcs`.
        target_label: usize,
        /// Enclosing 1-based source line.
        line: LineNumber,
    },
    /// Internal `WITH TEST AFTER` loop-latch conditional jump.
    InternalCondJump {
        /// Boxed termination condition.
        cond: Box<HirCondition>,
        /// Jump to `target_label` when `eval(cond) == jump_when`.
        jump_when: bool,
        /// Destination label ID in `HirDebugSession::label_pcs`.
        target_label: usize,
        /// Enclosing 1-based source line.
        line: LineNumber,
    },
    /// End-of-program sentinel halting execution.
    HaltProgram {
        /// Final 1-based source line.
        line: LineNumber,
    },
}

/// Directory mapping each `ProcedureId` to `(entry_pc, canonical_name, header_line)`.
type ProcedureDirectory = BTreeMap<ProcedureId, (usize, String, LineNumber)>;

/// Deterministic checkpointing COBOL HIR step-debugging session.
#[derive(Debug)]
pub struct HirDebugSession {
    /// Unique numeric session identifier.
    session_id: u64,
    /// Active COBOL dialect governing pre-COBOL-85 `ALPHABETIC` and packed sign checks.
    dialect: Dialect,
    /// Pre-COBOL-85 / vendor packed sign convention.
    packed_sign_policy: PackedSignPolicy,
    /// Data Division slab layout and field descriptors.
    slabs: ProgramSlabPlan,
    /// Populated symbol interner for literal decoding and paragraph breakpoint lookup.
    interner: SymbolInterner,
    /// Compiled flat instruction vector.
    insns: Vec<DebugInsn>,
    /// Resolved target PCs indexed by branch/jump label ID.
    label_pcs: Vec<usize>,
    /// Map of `ProcedureId -> (entry_pc, canonical_name, header_line)`.
    proc_directory: ProcedureDirectory,
    /// Correlated `(sourceLine, mlirRange, llvmRange, asmRange)` lookup table.
    correlations: BTreeMap<LineNumber, LineCorrelation>,
    /// Precomputed depth of each field index in `slabs.fields` for hierarchical watches.
    field_depths: Vec<usize>,
    /// Configured maximum VM step ceiling (`DEFAULT_MAX_DEBUG_STEPS` by default).
    max_steps: u64,
    /// Active user breakpoints.
    breakpoints: BTreeSet<Breakpoint>,
    /// Immutable step-`0` entry state used on [`DebugAction::Start`] and full rewinds.
    initial_state: VmState,
    /// Retained periodic `CoW` checkpoints (`checkpoints[0]` is always step `0`).
    checkpoints: Vec<VmState>,
    /// Live mutable VM execution state.
    state: VmState,
}

/// Scratch buffers staged for a single `UNSTRING ... INTO` target slot prior to slab writeback.
struct StagedUnstringSlot {
    /// Target `INTO` field byte buffer.
    into_buf: Vec<u8>,
    /// Target `INTO` field descriptor.
    into_desc: MoveFieldDesc,
    /// Optional `(delimiter_buf, delimiter_desc)` for `DELIMITER IN`.
    delim_pair: Option<(Vec<u8>, MoveFieldDesc)>,
    /// Character count populated for `COUNT IN`.
    count: i64,
}

/// Scratch operand bytes staged for a single `INSPECT ... TALLYING` clause.
struct StagedInspectTally {
    /// Zero-based index into the `counters` slice.
    counter_slot: usize,
    /// `CHARACTERS`, `ALL`, `LEADING`, `FIRST`, or `TRAILING` match mode.
    kind: InspectMatchKind,
    /// Evaluated match pattern bytes.
    pattern: Vec<u8>,
    /// Optional `AFTER INITIAL` delimiter bytes.
    after: Option<Vec<u8>>,
    /// Optional `BEFORE INITIAL` delimiter bytes.
    before: Option<Vec<u8>>,
}

/// Scratch operand bytes staged for a single `INSPECT ... REPLACING` clause.
struct StagedInspectReplace {
    /// `CHARACTERS`, `ALL`, `LEADING`, `FIRST`, or `TRAILING` match mode.
    kind: InspectMatchKind,
    /// Evaluated match pattern bytes.
    pattern: Vec<u8>,
    /// Evaluated replacement pattern bytes.
    by: Vec<u8>,
    /// Optional `AFTER INITIAL` delimiter bytes.
    after: Option<Vec<u8>>,
    /// Optional `BEFORE INITIAL` delimiter bytes.
    before: Option<Vec<u8>>,
}

/// Enclosing control-flow jump labels active during bytecode compilation.
#[derive(Clone, Copy, Default)]
struct FlowTargets {
    /// Enclosing loop break target label (`EXIT PERFORM`).
    loop_break: Option<usize>,
    /// Enclosing loop cycle target label (`EXIT PERFORM CYCLE`).
    loop_cycle: Option<usize>,
    /// Enclosing sentence end target label (`NEXT SENTENCE`).
    next_sentence: Option<usize>,
    /// Current paragraph return-check label (`EXIT PARAGRAPH`).
    para_return: Option<usize>,
    /// Current section return-check label (`EXIT SECTION`).
    sec_return: Option<usize>,
}

/// Mutable bytecode builder resolving forward jumps via a flat `label_pcs` table.
struct BytecodeBuilder<'a> {
    /// Source map resolving statement line numbers.
    source_map: &'a SourceMap,
    /// Symbol interner resolving paragraph names.
    interner: &'a SymbolInterner,
    /// Emitted linear VM instructions.
    insns: Vec<DebugInsn>,
    /// Resolved instruction PCs indexed by label ID.
    label_pcs: Vec<usize>,
}
