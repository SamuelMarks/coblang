//! Deterministic, copy-on-write checkpointing COBOL HIR execution and step-debugging machine
//! (`#![forbid(unsafe_code)]`) backed by flat storage slabs (`WORKING-STORAGE`, `LOCAL-STORAGE`,
//! `LINKAGE`) and pure-Rust workspace crates `coblang-decimal`, `coblang-pic`,
//! `coblang-intrinsics`, `coblang-rt-core`, and `coblang-xml-json`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use core::cmp::Ordering;
use core::ops::Range;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use coblang_common::{
    CoblangError, DataItemId, Dialect, LineNumber, PointerByteWidth, ProcedureId, Result,
    ScaleFactor, SourceSpan, SymbolId,
};
use coblang_decimal::{
    FixedDecimal, HighOrderPolicy, OverpunchDialect, PackedSignPolicy, RoundingMode,
    SizeErrorStatus,
};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    DataCategory, HirAdvancing, HirBinOp, HirCondition, HirConstValue, HirDisplayDevice,
    HirDivideRemainderSpec, HirExpr, HirFigurative, HirFlowExitKind, HirInspectAction,
    HirInspectQualifier, HirInspectSpec, HirJsonGenerateStmt, HirLoopKind, HirLoopTest, HirM12Arg,
    HirM12Callee, HirM20Stmt, HirMarkupNameOverride, HirPlace, HirProgram, HirRelOp, HirRounding,
    HirSignConvention, HirSortDirection, HirSortTableSpec, HirStmt, HirStringDelim, HirStringSpec,
    HirTruthValue, HirType, HirUnstringMode, HirUnstringSpec,
};
use coblang_intrinsics::{
    IntrinsicId,
    math::{math_abs, math_factorial, math_mod, math_rem, math_sign, math_sqrt},
    stats::{stats_max, stats_mean, stats_min, stats_sum},
    strings::{
        MeasuredItem, TrimDirection as IntrTrimDir, str_byte_length, str_concatenate, str_length,
        str_lower_case, str_reverse, str_trim, str_upper_case,
    },
};
use coblang_pic::{
    InspectConvertSpec, InspectMatchKind, InspectOperand, InspectReplaceClause, InspectTallyClause,
    InspectWindowSpec, MoveFieldDesc, MoveSource, StringDelimiter, StringFlowOutcome,
    StringSourcePiece, UnstringDelimSpec, UnstringIntoSlot, UnstringMatchMode,
    check_field_is_numeric, decode_numeric_field, execute_inspect_converting,
    execute_inspect_tallying_and_replacing, execute_move, execute_string, execute_unstring,
    format_field_for_display, store_decimal_to_field,
};
use coblang_rt_core::field_ops::RelCmpOp;
use coblang_xml_json::{
    CobolFieldName, DataNode, JsonGenerateOptions, NameMapping, NameOverride, ValueCategory,
    json_generate_into_buffer,
};

use crate::ir_showcase::{
    FieldSlabEntry, LineCorrelation, ProgramSlabPlan, ShowcaseAsmTarget, SlabSectionKind,
    compile_hir_showcase, encode_const_into_slice, parse_hir_const_decimal, select_primary_program,
};
use crate::playground_sdk::{
    FrontendCompileOptions, LoweredFrontendUnit, coblang_wasm_lower_hir_with_options,
};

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

impl DebugStopReason {
    /// Returns the canonical camelCase protocol tag string for JSON serialization.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::PausedAtEntry => "pausedAtEntry",
            Self::Step => "step",
            Self::BreakpointLine(_) => "breakpointLine",
            Self::BreakpointParagraph(_) => "breakpointParagraph",
            Self::Halted => "halted",
            Self::BreakpointsSynced => "breakpointsSynced",
        }
    }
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

/// Compiles `source_text` across all 17 dialects, executes a bounded deterministic run to pre-bake
/// standalone `.wasm` `DISPLAY` output, and produces the full [`crate::ir_showcase::ShowcaseCompileOutput`].
///
/// # Arguments
///
/// * `virtual_filename` - Virtual filename for spans and diagnostics.
/// * `source_text` - Raw UTF-8 COBOL source text.
/// * `options` - Explicit [`FrontendCompileOptions`] (`Dialect`, `OptimizationLevel`, `SourceFormat`, `PointerByteWidth`).
/// * `asm_target` - Target assembly architecture (`.wat`, `x86_64` Intel/AT&T, or `AArch64`).
///
/// # Errors
///
/// Returns [`CoblangError`] on frontend compilation failure or `.wasm` binary validation failure.
pub fn compile_cobol_showcase(
    virtual_filename: &str,
    source_text: &str,
    options: &FrontendCompileOptions,
    asm_target: ShowcaseAsmTarget,
) -> Result<crate::ir_showcase::ShowcaseCompileOutput> {
    let unit = coblang_wasm_lower_hir_with_options(virtual_filename, source_text, options)?;
    let (stdout_bytes, exit_code) = match run_hir_program_to_completion(&unit, 100_000) {
        Ok(rep) => (rep.stdout.into_bytes(), rep.return_code),
        Err(_) => (Vec::new(), 0),
    };
    compile_hir_showcase(&unit, asm_target, &stdout_bytes, exit_code)
}

/// Runs a lowered [`LoweredFrontendUnit`] deterministically to completion under `max_steps` fuel.
///
/// # Arguments
///
/// * `unit` - Semantic-verified [`LoweredFrontendUnit`].
/// * `max_steps` - Maximum VM instruction step budget (`0` defaults to [`DEFAULT_MAX_DEBUG_STEPS`]).
///
/// # Errors
///
/// Returns [`CoblangError::HirDebuggerLimitExceeded`] if execution exceeds `max_steps`, or
/// [`CoblangError::WasmShowcaseProtocol`] if `unit` has no executable program.
pub fn run_hir_program_to_completion(
    unit: &LoweredFrontendUnit,
    max_steps: u64,
) -> Result<CobolExecutionReport> {
    let mut session = HirDebugSession::from_lowered_unit(1, unit, Vec::new(), max_steps)?;
    let snap = session.apply(DebugAction::Continue)?;
    Ok(CobolExecutionReport {
        return_code: snap.return_code,
        stdout: snap.stdout,
        stderr: snap.stderr,
        executed_steps: snap.step_count,
        watches: snap.watches,
    })
}

// ============================================================================
// Flat Bytecode VM Representation & Copy-on-Write Checkpointing State
// ============================================================================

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

/// Linear VM instruction compiled from a [`HirProgram`].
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

impl HirDebugSession {
    /// Compiles `source_text` with `options` (and `asm_target` for [`LineCorrelation`]) and constructs
    /// a ready-to-step [`HirDebugSession`] paused at step `0`.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Numeric session handle (`>= 1`).
    /// * `virtual_filename` - Display filename for spans and diagnostics.
    /// * `source_text` - Raw UTF-8 COBOL source text.
    /// * `options` - Explicit [`FrontendCompileOptions`].
    /// * `asm_target` - Target assembly flavor for [`LineCorrelation`].
    /// * `max_steps` - Deterministic step budget (`0` uses [`DEFAULT_MAX_DEBUG_STEPS`]).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if COBOL compilation fails or the unit has no executable program.
    pub fn from_source(
        session_id: u64,
        virtual_filename: &str,
        source_text: &str,
        options: &FrontendCompileOptions,
        asm_target: ShowcaseAsmTarget,
        max_steps: u64,
    ) -> Result<Self> {
        let unit = coblang_wasm_lower_hir_with_options(virtual_filename, source_text, options)?;
        let showcase = compile_hir_showcase(&unit, asm_target, &[], 0)?;
        Self::from_lowered_unit(session_id, &unit, showcase.line_correlations, max_steps)
    }

    /// Constructs an [`HirDebugSession`] directly from an already-lowered [`LoweredFrontendUnit`].
    ///
    /// # Arguments
    ///
    /// * `session_id` - Numeric session handle.
    /// * `unit` - Lowered HIR unit.
    /// * `line_correlations` - Optional precomputed [`LineCorrelation`] table.
    /// * `max_steps` - Maximum VM instruction step ceiling (`0` uses [`DEFAULT_MAX_DEBUG_STEPS`]).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] if `unit` contains no executable program.
    pub fn from_lowered_unit(
        session_id: u64,
        unit: &LoweredFrontendUnit,
        line_correlations: Vec<LineCorrelation>,
        max_steps: u64,
    ) -> Result<Self> {
        let prog = select_primary_program(&unit.resolved.0).ok_or_else(|| {
            CoblangError::WasmShowcaseProtocol {
                endpoint: "HirDebugSession::from_lowered_unit",
                message: String::from(
                    "HIR module contains no executable PROGRAM-ID or FUNCTION-ID",
                ),
            }
        })?;
        let ptr_width = PointerByteWidth::Bytes4;
        let slabs = ProgramSlabPlan::build(prog, ptr_width, &unit.source_map, &unit.interner);
        let (insns, label_pcs, proc_directory) = compile_program_bytecode(
            prog,
            &unit.source_map,
            &unit.interner,
            slabs.program_loc.line,
        );
        let packed_sign_policy = match prog.formatting.sign_convention {
            HirSignConvention::IbmMainframe | HirSignConvention::EbcdicNative => {
                PackedSignPolicy::Ibm
            }
            HirSignConvention::AsciiGnu
            | HirSignConvention::EbcdicOverpunch
            | HirSignConvention::MicroFocus => PackedSignPolicy::Gnu,
        };
        let field_depths = compute_field_depths(&slabs);
        let correlations = line_correlations
            .into_iter()
            .map(|c| (c.source_line, c))
            .collect();
        let eff_max_steps = if max_steps == 0 {
            DEFAULT_MAX_DEBUG_STEPS
        } else {
            max_steps
        };

        let mut entry_state = VmState {
            pc: 0,
            step_count: 0,
            user_steps: 0,
            halted: false,
            return_code: 0,
            working_slab: Arc::new(slabs.working_init.clone()),
            local_slab: Arc::new(slabs.local_init.clone()),
            linkage_slab: Arc::new(slabs.linkage_init.clone()),
            stdout: String::new(),
            stderr: String::new(),
            perform_stack: Vec::new(),
            alter_overrides: BTreeMap::new(),
            switch_bits: 0,
            current_proc_id: None,
            current_paragraph: None,
        };
        advance_to_initial_pausable_pc(&insns, &mut entry_state);
        let step_zero = entry_state.clone();

        Ok(Self {
            session_id,
            dialect: unit.dialect,
            packed_sign_policy,
            slabs,
            interner: unit.interner.clone(),
            insns,
            label_pcs,
            proc_directory,
            correlations,
            field_depths,
            max_steps: eff_max_steps,
            breakpoints: BTreeSet::new(),
            initial_state: step_zero.clone(),
            checkpoints: vec![step_zero],
            state: entry_state,
        })
    }

    /// Returns the numeric session identifier.
    #[must_use]
    pub const fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Resolves a case-insensitive COBOL paragraph or section name into a [`Breakpoint::Paragraph`].
    ///
    /// # Arguments
    ///
    /// * `paragraph_name` - Raw COBOL paragraph/section identifier (e.g. `"CALC-TAX"`).
    #[must_use]
    pub fn resolve_paragraph_breakpoint(&self, paragraph_name: &str) -> Option<Breakpoint> {
        let upper = paragraph_name.trim().to_ascii_uppercase();
        for insn in &self.insns {
            if let DebugInsn::ParagraphEntry {
                name_sym,
                name_text,
                ..
            } = insn
                && name_text == &upper
            {
                return Some(Breakpoint::Paragraph(*name_sym));
            }
        }
        None
    }

    /// Captures a read-only [`DebuggerSnapshot`] of the current VM state with `reason`.
    ///
    /// # Arguments
    ///
    /// * `reason` - [`DebugStopReason`] explaining why execution is paused.
    #[must_use]
    pub fn snapshot(&self, reason: DebugStopReason) -> DebuggerSnapshot {
        let current_line = if self.state.halted {
            None
        } else {
            self.current_line()
        };
        let active_correlation = current_line.and_then(|ln| self.correlations.get(&ln).copied());
        let call_stack = self
            .state
            .perform_stack
            .iter()
            .map(|f| f.meta.clone())
            .collect();
        let watches = self.collect_watch_variables();

        DebuggerSnapshot {
            session_id: self.session_id,
            step_count: self.state.step_count,
            statement_steps: self.state.user_steps,
            checkpoint_count: self.checkpoints.len(),
            halted: self.state.halted,
            stop_reason: reason,
            return_code: self.state.return_code,
            current_line,
            current_paragraph: self.state.current_paragraph.clone(),
            active_correlation,
            call_stack,
            watches,
            stdout: self.state.stdout.clone(),
            stderr: self.state.stderr.clone(),
        }
    }

    /// Replaces the active breakpoint set in-place without advancing execution.
    ///
    /// # Arguments
    ///
    /// * `bps` - Active [`Breakpoint`] collection.
    pub fn set_breakpoints(&mut self, bps: impl IntoIterator<Item = Breakpoint>) {
        self.breakpoints = bps.into_iter().collect();
    }

    /// Resets VM state and checkpoint history back to step `0` and returns the entry [`DebuggerSnapshot`].
    pub fn reset_to_entry(&mut self) -> DebuggerSnapshot {
        self.state = self.initial_state.clone();
        self.checkpoints.clear();
        self.checkpoints.push(self.initial_state.clone());
        let reason = if self.state.halted {
            DebugStopReason::Halted
        } else {
            DebugStopReason::PausedAtEntry
        };
        self.snapshot(reason)
    }

    /// Executes one [`DebugAction`] (`Start`, `Continue`, `StepInto`, `StepOver`, `StepOut`,
    /// `StepBack`, or `SyncBreakpoints`) and returns the resulting [`DebuggerSnapshot`].
    ///
    /// # Arguments
    ///
    /// * `action` - Debugger command to apply.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::HirDebuggerLimitExceeded`] if forward execution exceeds `max_steps`.
    pub fn apply(&mut self, action: DebugAction) -> Result<DebuggerSnapshot> {
        match action {
            DebugAction::Start => Ok(self.reset_to_entry()),
            DebugAction::SyncBreakpoints(bps) => {
                self.set_breakpoints(bps);
                Ok(self.snapshot(DebugStopReason::BreakpointsSynced))
            }
            DebugAction::Continue => self.run_continue(),
            DebugAction::StepInto => self.run_step_into(),
            DebugAction::StepOver => self.run_step_over(),
            DebugAction::StepOut => self.run_step_out(),
            DebugAction::StepBack => self.run_step_back(),
        }
    }

    /// Implements [`DebugAction::Continue`].
    ///
    /// # Errors
    ///
    /// Propagates [`CoblangError::HirDebuggerLimitExceeded`] on fuel exhaustion.
    fn run_continue(&mut self) -> Result<DebuggerSnapshot> {
        if self.state.halted {
            return Ok(self.snapshot(DebugStopReason::Halted));
        }
        loop {
            if let Some(bp_reason) = self.step_one_vm_insn(true)? {
                return Ok(self.snapshot(bp_reason));
            }
            if self.state.halted {
                return Ok(self.snapshot(DebugStopReason::Halted));
            }
            if let Some(ln) = self.pausable_stmt_line(self.state.pc)
                && self.breakpoints.contains(&Breakpoint::Line(ln))
            {
                return Ok(self.snapshot(DebugStopReason::BreakpointLine(ln)));
            }
        }
    }

    /// Implements [`DebugAction::StepInto`].
    ///
    /// # Errors
    ///
    /// Propagates [`CoblangError::HirDebuggerLimitExceeded`] on fuel exhaustion.
    fn run_step_into(&mut self) -> Result<DebuggerSnapshot> {
        if self.state.halted {
            return Ok(self.snapshot(DebugStopReason::Halted));
        }
        loop {
            let _ignored = self.step_one_vm_insn(false)?;
            if self.state.halted {
                return Ok(self.snapshot(DebugStopReason::Halted));
            }
            if self.is_pausable_pc(self.state.pc) {
                return Ok(self.snapshot(DebugStopReason::Step));
            }
        }
    }

    /// Implements [`DebugAction::StepOver`] (stepping across an entire `PERFORM ... THRU` call).
    ///
    /// # Errors
    ///
    /// Propagates [`CoblangError::HirDebuggerLimitExceeded`] on fuel exhaustion.
    fn run_step_over(&mut self) -> Result<DebuggerSnapshot> {
        if self.state.halted {
            return Ok(self.snapshot(DebugStopReason::Halted));
        }
        let start_depth = self.state.perform_stack.len();
        loop {
            let inside_callee = self.state.perform_stack.len() > start_depth;
            if let Some(bp_reason) = self.step_one_vm_insn(inside_callee)? {
                return Ok(self.snapshot(bp_reason));
            }
            if self.state.halted {
                return Ok(self.snapshot(DebugStopReason::Halted));
            }
            if let Some(ln) = self.pausable_stmt_line(self.state.pc) {
                if self.state.perform_stack.len() > start_depth {
                    if self.breakpoints.contains(&Breakpoint::Line(ln)) {
                        return Ok(self.snapshot(DebugStopReason::BreakpointLine(ln)));
                    }
                } else {
                    return Ok(self.snapshot(DebugStopReason::Step));
                }
            }
        }
    }

    /// Implements [`DebugAction::StepOut`] (finishing the active `PERFORM` frame).
    ///
    /// # Errors
    ///
    /// Propagates [`CoblangError::HirDebuggerLimitExceeded`] on fuel exhaustion.
    fn run_step_out(&mut self) -> Result<DebuggerSnapshot> {
        if self.state.halted {
            return Ok(self.snapshot(DebugStopReason::Halted));
        }
        let Some(target_depth) = self.state.perform_stack.len().checked_sub(1) else {
            return self.run_continue();
        };
        loop {
            if let Some(bp_reason) = self.step_one_vm_insn(true)? {
                return Ok(self.snapshot(bp_reason));
            }
            if self.state.halted {
                return Ok(self.snapshot(DebugStopReason::Halted));
            }
            if let Some(ln) = self.pausable_stmt_line(self.state.pc) {
                if self.breakpoints.contains(&Breakpoint::Line(ln)) {
                    return Ok(self.snapshot(DebugStopReason::BreakpointLine(ln)));
                }
                if self.state.perform_stack.len() <= target_depth {
                    return Ok(self.snapshot(DebugStopReason::Step));
                }
            }
        }
    }

    /// Implements [`DebugAction::StepBack`] via deterministic `512`-step `CoW` checkpoint replay.
    ///
    /// # Errors
    ///
    /// Propagates [`CoblangError::HirDebuggerLimitExceeded`] if replay unexpectedly trips fuel.
    fn run_step_back(&mut self) -> Result<DebuggerSnapshot> {
        if self.state.user_steps == 0 {
            return Ok(self.reset_to_entry());
        }

        let target_user_steps = self.state.user_steps - 1;
        let cp_idx = self
            .checkpoints
            .partition_point(|cp| cp.user_steps < target_user_steps)
            .saturating_sub(1);
        let restored = self
            .checkpoints
            .get(cp_idx)
            .unwrap_or(&self.initial_state)
            .clone();
        self.state = restored;
        self.checkpoints.truncate(cp_idx + 1);

        let reason = if target_user_steps == 0 {
            DebugStopReason::PausedAtEntry
        } else {
            DebugStopReason::Step
        };
        self.replay_forward_to_user_step(target_user_steps)
            .map(|()| self.snapshot(reason))
    }

    /// Replays VM instructions forward from a checkpoint until `user_steps == target_user_steps` at a pausable PC.
    ///
    /// # Arguments
    ///
    /// * `target_user_steps` - Target user-visible statement count.
    ///
    /// # Errors
    ///
    /// Propagates [`CoblangError::HirDebuggerLimitExceeded`] if fuel is exceeded during replay.
    fn replay_forward_to_user_step(&mut self, target_user_steps: u64) -> Result<()> {
        if self.state.user_steps < target_user_steps || !self.is_pausable_pc(self.state.pc) {
            self.step_one_vm_insn(false)
                .and_then(|_| self.replay_forward_to_user_step(target_user_steps))
        } else {
            Ok(())
        }
    }

    /// Resolves a branch/jump label ID to its compiled instruction PC.
    ///
    /// # Arguments
    ///
    /// * `label_id` - Index into `self.label_pcs`.
    fn label_pc(&self, label_id: usize) -> usize {
        self.label_pcs
            .get(label_id)
            .copied()
            .unwrap_or(self.state.pc + 1)
    }

    /// Returns `Some(line)` when `pc` points to a user-pausable [`DebugInsn::ExecStmt`].
    ///
    /// # Arguments
    ///
    /// * `pc` - Instruction index.
    fn pausable_stmt_line(&self, pc: usize) -> Option<LineNumber> {
        match self.insns.get(pc) {
            Some(DebugInsn::ExecStmt { line, .. }) => Some(*line),
            _ => None,
        }
    }

    /// Returns `true` when `pc` points to a user-pausable [`DebugInsn::ExecStmt`].
    ///
    /// # Arguments
    ///
    /// * `pc` - Instruction index.
    fn is_pausable_pc(&self, pc: usize) -> bool {
        self.pausable_stmt_line(pc).is_some()
    }

    /// Returns the 1-based COBOL source line of the current instruction.
    fn current_line(&self) -> Option<LineNumber> {
        self.insns.get(self.state.pc).map(|insn| match insn {
            DebugInsn::ParagraphEntry { line, .. }
            | DebugInsn::ParagraphReturnCheck { line, .. }
            | DebugInsn::ExecStmt { line, .. }
            | DebugInsn::InternalJump { line, .. }
            | DebugInsn::InternalCondJump { line, .. }
            | DebugInsn::HaltProgram { line } => *line,
        })
    }

    /// Executes a single VM instruction, enforcing `max_steps` and recording `512`-step checkpoints.
    ///
    /// # Arguments
    ///
    /// * `honor_para_bp` - Whether entering a [`DebugInsn::ParagraphEntry`] checks [`Breakpoint::Paragraph`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::HirDebuggerLimitExceeded`] when `step_count >= max_steps`.
    fn step_one_vm_insn(&mut self, honor_para_bp: bool) -> Result<Option<DebugStopReason>> {
        if self.state.step_count >= self.max_steps {
            let last_line = self.current_line().unwrap_or(LineNumber::ONE);
            return Err(CoblangError::HirDebuggerLimitExceeded {
                max_steps: self.max_steps,
                observed_steps: self.state.step_count.saturating_add(1),
                last_line,
            });
        }

        let insn = self
            .insns
            .get(self.state.pc)
            .cloned()
            .unwrap_or(DebugInsn::HaltProgram {
                line: self.slabs.program_loc.line,
            });

        self.state.step_count = self.state.step_count.saturating_add(1);
        let mut para_bp_hit: Option<DebugStopReason> = None;

        match insn {
            DebugInsn::ParagraphEntry {
                proc_id,
                name_sym,
                name_text,
                ..
            } => {
                self.state.current_proc_id = Some(proc_id);
                self.state.current_paragraph = Some(name_text.clone());
                self.state.pc += 1;
                if honor_para_bp && self.breakpoints.contains(&Breakpoint::Paragraph(name_sym)) {
                    self.advance_past_non_pausable_headers();
                    para_bp_hit = Some(DebugStopReason::BreakpointParagraph(name_text));
                }
            }
            DebugInsn::ParagraphReturnCheck { proc_id, .. } => {
                if let Some(popped) = self
                    .state
                    .perform_stack
                    .pop_if(|frame| frame.end_proc == proc_id)
                {
                    self.state.pc = popped.return_pc;
                } else {
                    self.state.pc += 1;
                }
            }
            DebugInsn::InternalJump { target_label, .. } => {
                self.state.pc = self.label_pc(target_label);
            }
            DebugInsn::InternalCondJump {
                cond,
                jump_when,
                target_label,
                ..
            } => {
                if self.eval_condition(&cond) == jump_when {
                    self.state.pc = self.label_pc(target_label);
                } else {
                    self.state.pc += 1;
                }
            }
            DebugInsn::HaltProgram { .. } => {
                self.state.halted = true;
            }
            DebugInsn::ExecStmt { stmt, .. } => {
                self.execute_flattened_stmt(&stmt);
                self.state.user_steps = self.state.user_steps.saturating_add(1);
            }
        }

        if self
            .state
            .step_count
            .is_multiple_of(CHECKPOINT_INTERVAL_STEPS)
        {
            self.checkpoints.push(self.state.clone());
        }
        Ok(para_bp_hit)
    }

    /// Advances past consecutive non-pausable paragraph/section headers after a paragraph breakpoint hit
    /// so `current_line()` points directly at the paragraph's first executable statement.
    fn advance_past_non_pausable_headers(&mut self) {
        loop {
            match self.insns.get(self.state.pc) {
                Some(DebugInsn::ParagraphEntry {
                    proc_id, name_text, ..
                }) => {
                    self.state.current_proc_id = Some(*proc_id);
                    self.state.current_paragraph = Some(name_text.clone());
                    self.state.pc += 1;
                }
                Some(DebugInsn::ParagraphReturnCheck { .. }) => {
                    self.state.pc += 1;
                }
                _ => break,
            }
        }
    }

    /// Executes a single [`FlattenedStmt`] and updates `self.state.pc`.
    ///
    /// # Arguments
    ///
    /// * `stmt` - Statement payload to execute.
    fn execute_flattened_stmt(&mut self, stmt: &FlattenedStmt) {
        match stmt {
            FlattenedStmt::Move { src, dst } => {
                self.exec_move(src, dst);
                self.state.pc += 1;
            }
            FlattenedStmt::AssignArith {
                targets,
                expr,
                has_handler,
                on_size_label,
                not_on_size_label,
            } => {
                let size_err = self.exec_assign_arith(targets, expr, *has_handler);
                self.state.pc = if *has_handler {
                    self.label_pc(if size_err {
                        *on_size_label
                    } else {
                        *not_on_size_label
                    })
                } else {
                    self.state.pc + 1
                };
            }
            FlattenedStmt::DivideRem {
                spec,
                has_handler,
                on_size_label,
                not_on_size_label,
            } => {
                let size_err = self.exec_divide_rem(spec, *has_handler);
                self.state.pc = if *has_handler {
                    self.label_pc(if size_err {
                        *on_size_label
                    } else {
                        *not_on_size_label
                    })
                } else {
                    self.state.pc + 1
                };
            }
            FlattenedStmt::Display {
                operands,
                device,
                advancing,
            } => {
                self.exec_display(operands, *device, *advancing);
                self.state.pc += 1;
            }
            FlattenedStmt::Initialize { targets } => {
                self.exec_initialize(targets);
                self.state.pc += 1;
            }
            FlattenedStmt::StringConcat {
                spec,
                overflow_label,
                not_overflow_label,
            } => {
                let overflowed = self.exec_string_verb(spec);
                self.state.pc = self.label_pc(if overflowed {
                    *overflow_label
                } else {
                    *not_overflow_label
                });
            }
            FlattenedStmt::UnstringSplit {
                spec,
                overflow_label,
                not_overflow_label,
            } => {
                let overflowed = self.exec_unstring_verb(spec);
                self.state.pc = self.label_pc(if overflowed {
                    *overflow_label
                } else {
                    *not_overflow_label
                });
            }
            FlattenedStmt::InspectScan { spec } => {
                self.exec_inspect_verb(spec);
                self.state.pc += 1;
            }
            FlattenedStmt::JsonGen {
                spec,
                exc_label,
                not_exc_label,
            } => {
                let had_exc = self.exec_json_generate(spec);
                self.state.pc = self.label_pc(if had_exc { *exc_label } else { *not_exc_label });
            }
            other => self.execute_control_flow_stmt(other),
        }
    }

    /// Executes control-flow, table-sort, switch, and program-termination [`FlattenedStmt`] variants.
    ///
    /// # Arguments
    ///
    /// * `stmt` - Control-flow statement payload.
    fn execute_control_flow_stmt(&mut self, stmt: &FlattenedStmt) {
        match stmt {
            FlattenedStmt::PerformCall {
                start_proc,
                end_proc,
                call_line,
            } => {
                let return_pc = self.state.pc + 1;
                if let Some((entry_pc, start_name, target_line)) =
                    self.proc_directory.get(start_proc).cloned()
                {
                    let thru_paragraph = self
                        .proc_directory
                        .get(end_proc)
                        .map_or(start_name.as_str(), |(_, n, _)| n.as_str())
                        .to_owned();
                    self.state.perform_stack.push(RuntimePerformFrame {
                        end_proc: *end_proc,
                        return_pc,
                        meta: PerformStackFrame {
                            paragraph: start_name,
                            thru_paragraph,
                            call_site_line: *call_line,
                            target_line,
                        },
                    });
                    self.state.pc = entry_pc;
                } else {
                    self.state.pc = return_pc;
                }
            }
            FlattenedStmt::BranchCond {
                cond,
                target_label,
                jump_when,
            } => {
                if self.eval_condition(cond) == *jump_when {
                    self.state.pc = self.label_pc(*target_label);
                } else {
                    self.state.pc += 1;
                }
            }
            FlattenedStmt::GotoProc {
                targets,
                depending_on,
            } => self.exec_goto(targets, depending_on.as_ref()),
            FlattenedStmt::AlterProc { pairs } => {
                for (src_p, dst_p) in pairs {
                    self.state.alter_overrides.insert(*src_p, *dst_p);
                }
                self.state.pc += 1;
            }
            FlattenedStmt::SetSwitchState {
                switch_index,
                turn_on,
            } => {
                let bit = 1_u64.checked_shl(u32::from(*switch_index)).unwrap_or(0);
                if *turn_on {
                    self.state.switch_bits |= bit;
                } else {
                    self.state.switch_bits &= !bit;
                }
                self.state.pc += 1;
            }
            FlattenedStmt::SortTableInMem { spec } => {
                self.exec_sort_table(spec);
                self.state.pc += 1;
            }
            FlattenedStmt::Terminate { code } => {
                if let Some(expr) = code {
                    let (val, _) = self.eval_decimal_expr(expr);
                    self.state.return_code = decimal_to_i32(&val);
                }
                self.state.halted = true;
            }
            _ => {
                self.state.pc += 1;
            }
        }
    }

    // ========================================================================
    // Storage Slab Access, Watch Formatting, & Statement Semantics
    // ========================================================================

    /// Borrows the read-only byte slice of `slab`.
    ///
    /// # Arguments
    ///
    /// * `slab` - Target [`SlabSectionKind`].
    fn slab_bytes(&self, slab: SlabSectionKind) -> &[u8] {
        match slab {
            SlabSectionKind::WorkingStorage => self.state.working_slab.as_slice(),
            SlabSectionKind::LocalStorage => self.state.local_slab.as_slice(),
            SlabSectionKind::Linkage => self.state.linkage_slab.as_slice(),
        }
    }

    /// Obtains copy-on-write mutable access to `slab` via `Arc::make_mut`.
    ///
    /// # Arguments
    ///
    /// * `slab` - Target [`SlabSectionKind`].
    fn slab_bytes_mut(&mut self, slab: SlabSectionKind) -> &mut [u8] {
        match slab {
            SlabSectionKind::WorkingStorage => {
                Arc::make_mut(&mut self.state.working_slab).as_mut_slice()
            }
            SlabSectionKind::LocalStorage => {
                Arc::make_mut(&mut self.state.local_slab).as_mut_slice()
            }
            SlabSectionKind::Linkage => Arc::make_mut(&mut self.state.linkage_slab).as_mut_slice(),
        }
    }

    /// Mutates a pre-clamped byte `range` inside `slab` in-place via `op`.
    ///
    /// # Arguments
    ///
    /// * `slab` - Target [`SlabSectionKind`].
    /// * `range` - Clamped byte range within `slab`.
    /// * `op` - Mutation closure receiving `&mut [u8]`.
    fn with_slab_range_mut<R>(
        &mut self,
        slab: SlabSectionKind,
        range: Range<usize>,
        op: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        self.slab_bytes_mut(slab).get_mut(range).map(op)
    }

    /// Resolves `place` (including 1-based subscripts and reference modification) to
    /// `(SlabSectionKind, Range<usize>, MoveFieldDesc)`.
    ///
    /// # Arguments
    ///
    /// * `place` - Addressable [`HirPlace`].
    fn resolve_place(&self, place: &HirPlace) -> (SlabSectionKind, Range<usize>, MoveFieldDesc) {
        let Some(entry) = self.slabs.field(place.item) else {
            return (
                SlabSectionKind::WorkingStorage,
                0..0,
                MoveFieldDesc::standard_gnu(place.effective_ty.clone()),
            );
        };
        let mut offset = entry.slab_offset;
        for (sub_expr, stride) in &place.subscripts {
            let (sub_dec, _) = self.eval_decimal_expr(sub_expr);
            let idx_one_based = decimal_to_i64(&sub_dec).max(1);
            let zero_idx = usize::try_from(idx_one_based - 1).unwrap_or(0);
            offset = offset.saturating_add(zero_idx.saturating_mul(*stride as usize));
        }
        let mut len = (place.effective_ty.static_byte_size() as usize).max(1);
        let mut field_desc = entry.desc.clone();
        field_desc.ty = place.effective_ty.clone();

        if let Some(rm) = &place.refmod {
            let (off_dec, _) = self.eval_decimal_expr(&rm.offset);
            let rm_start_1 = decimal_to_i64(&off_dec).max(1);
            let rel_off = usize::try_from(rm_start_1 - 1)
                .unwrap_or(0)
                .min(entry.single_byte_size);
            let max_rem = entry.single_byte_size.saturating_sub(rel_off);
            let rm_len = rm.length.as_deref().map_or(max_rem, |l_expr| {
                let (l_dec, _) = self.eval_decimal_expr(l_expr);
                usize::try_from(decimal_to_i64(&l_dec).max(0))
                    .unwrap_or(0)
                    .min(max_rem)
            });
            offset = offset.saturating_add(rel_off);
            len = rm_len;
        }

        let slab_len = self.slab_bytes(entry.slab).len();
        let clamped_start = offset.min(slab_len);
        let clamped_end = clamped_start.saturating_add(len).min(slab_len);
        (entry.slab, clamped_start..clamped_end, field_desc)
    }

    /// Evaluates `MOVE src TO dst`.
    ///
    /// # Arguments
    ///
    /// * `src` - Source [`HirExpr`].
    /// * `dst` - Destination [`HirPlace`].
    fn exec_move(&mut self, src: &HirExpr, dst: &HirPlace) {
        let (dst_slab, dst_range, dst_desc) = self.resolve_place(dst);
        if dst_range.is_empty() {
            return;
        }
        match src {
            HirExpr::Place(src_place) => {
                let (src_slab, src_range, src_desc) = self.resolve_place(src_place);
                let src_snapshot = self
                    .slab_bytes(src_slab)
                    .get(src_range)
                    .unwrap_or(&[])
                    .to_vec();
                let _moved: Option<_> =
                    self.with_slab_range_mut(dst_slab, dst_range, |dst_slice| {
                        execute_move(
                            MoveSource::Field {
                                bytes: &src_snapshot,
                                desc: &src_desc,
                            },
                            dst_slice,
                            &dst_desc,
                        )
                    });
            }
            HirExpr::Const { value, .. } => {
                let interner = self.interner.clone();
                let _enc: Option<()> = self.with_slab_range_mut(dst_slab, dst_range, |dst_slice| {
                    encode_const_into_slice(value, dst_slice, &dst_desc, &interner);
                });
            }
            _ => {
                if matches!(
                    dst_desc.category(),
                    DataCategory::Numeric | DataCategory::NumericEdited
                ) {
                    let (val, _) = self.eval_decimal_expr(src);
                    let _moved: Option<_> =
                        self.with_slab_range_mut(dst_slab, dst_range, |dst_slice| {
                            execute_move(MoveSource::Decimal(val), dst_slice, &dst_desc)
                        });
                } else {
                    let bytes = self.eval_display_bytes(src);
                    let _moved: Option<_> =
                        self.with_slab_range_mut(dst_slab, dst_range, |dst_slice| {
                            execute_move(
                                MoveSource::AlphanumericLiteral(&bytes),
                                dst_slice,
                                &dst_desc,
                            )
                        });
                }
            }
        }
        self.sync_return_code_if_special(dst.item);
    }

    /// Evaluates `COMPUTE` / `ADD` / `SUBTRACT` / `MULTIPLY` / `DIVIDE` into `targets`,
    /// returning `true` when `SIZE ERROR` occurred.
    ///
    /// # Arguments
    ///
    /// * `targets` - Target places paired with [`HirRounding`].
    /// * `expr` - Arithmetic expression.
    /// * `check_overflow` - `true` when `ON SIZE ERROR` / `NOT ON SIZE ERROR` is attached.
    fn exec_assign_arith(
        &mut self,
        targets: &[(HirPlace, HirRounding)],
        expr: &HirExpr,
        check_overflow: bool,
    ) -> bool {
        let (val, eval_err) = self.eval_decimal_expr(expr);
        if eval_err {
            return true;
        }
        let high_policy = if check_overflow {
            HighOrderPolicy::FlagOverflow
        } else {
            HighOrderPolicy::ModuloTruncate
        };
        let mut any_size_err = false;
        for (place, rnd) in targets {
            if self.store_single_numeric(place, &val, map_hir_rounding(*rnd), high_policy) {
                any_size_err = true;
            }
        }
        any_size_err
    }

    /// Evaluates `DIVIDE dividend BY divisor GIVING quotient REMAINDER remainder`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Divide-remainder specification.
    /// * `check_overflow` - Whether size-error handlers are attached.
    fn exec_divide_rem(&mut self, spec: &HirDivideRemainderSpec, check_overflow: bool) -> bool {
        let (num, e1) = self.eval_decimal_expr(&spec.dividend);
        let (den, e2) = self.eval_decimal_expr(&spec.divisor);
        if e1 || e2 || den.is_zero() {
            return true;
        }
        let (q_place, q_rnd) = &spec.quotient;
        let q_scale = extract_place_scale(q_place);
        let (q_val, q_st) = num
            .checked_div(&den, q_scale, map_hir_rounding(*q_rnd))
            .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Overflowed));
        if q_st.is_error() {
            return true;
        }
        let (prod, _) = q_val.checked_mul_infallible(&den);
        let (rem_val, _) = num.checked_sub_infallible(&prod);

        let high_policy = if check_overflow {
            HighOrderPolicy::FlagOverflow
        } else {
            HighOrderPolicy::ModuloTruncate
        };
        let q_err =
            self.store_single_numeric(q_place, &q_val, map_hir_rounding(*q_rnd), high_policy);
        if q_err {
            return true;
        }
        self.store_single_numeric(
            &spec.remainder,
            &rem_val,
            RoundingMode::Truncation,
            high_policy,
        )
    }

    /// Stores `val` into `place`, restoring previous bytes if `high_policy == FlagOverflow` trips.
    ///
    /// # Arguments
    ///
    /// * `place` - Target [`HirPlace`].
    /// * `val` - Computed [`FixedDecimal`].
    /// * `mode` - [`RoundingMode`].
    /// * `high_policy` - [`HighOrderPolicy`].
    fn store_single_numeric(
        &mut self,
        place: &HirPlace,
        val: &FixedDecimal,
        mode: RoundingMode,
        high_policy: HighOrderPolicy,
    ) -> bool {
        let (slab, range, field_desc) = self.resolve_place(place);
        let prev = self
            .slab_bytes(slab)
            .get(range.clone())
            .unwrap_or(&[])
            .to_vec();
        let st = self
            .with_slab_range_mut(slab, range.clone(), |dst| {
                store_decimal_to_field(val, dst, &field_desc, mode, high_policy).ok()
            })
            .flatten()
            .unwrap_or(SizeErrorStatus::Overflowed);
        if st.is_error() {
            if high_policy == HighOrderPolicy::FlagOverflow {
                let _restored: Option<()> =
                    self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(&prev));
            }
            return true;
        }
        self.sync_return_code_if_special(place.item);
        false
    }

    /// Updates `self.state.return_code` when `item_id` is the `RETURN-CODE` special register.
    ///
    /// # Arguments
    ///
    /// * `item_id` - Modified [`DataItemId`].
    fn sync_return_code_if_special(&mut self, item_id: DataItemId) {
        if let Some(entry) = self
            .slabs
            .field(item_id)
            .filter(|e| e.is_special_register && e.name == "RETURN-CODE")
        {
            let bytes = self
                .slab_bytes(entry.slab)
                .get(entry.slab_offset..entry.slab_offset + entry.single_byte_size)
                .unwrap_or(&[]);
            self.state.return_code = decimal_to_i32(
                &decode_numeric_field(bytes, &entry.desc).unwrap_or(FixedDecimal::ZERO),
            );
        }
    }

    /// Executes `DISPLAY`, appending formatted UTF-8 text to `stdout` or `stderr`.
    ///
    /// # Arguments
    ///
    /// * `operands` - Ordered `DISPLAY` expressions.
    /// * `device` - Output device (`Stdout`, `Stderr`, etc.).
    /// * `advancing` - Line advancing behavior (`AdvanceLine` vs `NoAdvancing`).
    fn exec_display(
        &mut self,
        operands: &[HirExpr],
        device: HirDisplayDevice,
        advancing: HirAdvancing,
    ) {
        let mut line_buf = String::new();
        for op in operands {
            let bytes = self.eval_display_bytes(op);
            line_buf.push_str(&String::from_utf8_lossy(&bytes));
        }
        if advancing == HirAdvancing::AdvanceLine {
            line_buf.push('\n');
        }
        if device == HirDisplayDevice::Stderr {
            self.state.stderr.push_str(&line_buf);
        } else {
            self.state.stdout.push_str(&line_buf);
        }
    }

    /// Executes `INITIALIZE` over `targets` (resetting elementary items to spaces/zeros).
    ///
    /// # Arguments
    ///
    /// * `targets` - Target places to reset.
    fn exec_initialize(&mut self, targets: &[HirPlace]) {
        for place in targets {
            let entries: Vec<FieldSlabEntry> =
                self.slabs.field(place.item).cloned().into_iter().collect();
            for entry in &entries {
                self.reset_item_recursive(entry);
            }
        }
    }

    /// Recursively resets `entry` (or its elementary children when a group) to category defaults.
    ///
    /// # Arguments
    ///
    /// * `entry` - [`FieldSlabEntry`] to reset.
    fn reset_item_recursive(&mut self, entry: &FieldSlabEntry) {
        if entry.children.is_empty() {
            let fig = match entry.desc.category() {
                DataCategory::Numeric | DataCategory::NumericEdited => HirFigurative::Zero,
                _ => HirFigurative::Space,
            };
            let end = entry.slab_offset.saturating_add(entry.single_byte_size);
            let _reset: Option<_> =
                self.with_slab_range_mut(entry.slab, entry.slab_offset..end, |dst| {
                    execute_move(MoveSource::Figurative(fig), dst, &entry.desc)
                });
        } else {
            let children: Vec<FieldSlabEntry> = entry
                .children
                .iter()
                .filter_map(|&cid| self.slabs.field(cid).cloned())
                .collect();
            for child_entry in &children {
                self.reset_item_recursive(child_entry);
            }
        }
    }

    /// Executes `STRING ... INTO ...`, returning `true` if `ON OVERFLOW` triggered.
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirStringSpec`].
    fn exec_string_verb(&mut self, spec: &HirStringSpec) -> bool {
        let mut ptr_val = spec.pointer.as_ref().map_or(1_i64, |p| {
            let (d, _) = self.eval_decimal_expr(&HirExpr::Place(p.clone()));
            decimal_to_i64(&d)
        });
        let raw_pieces: Vec<(Vec<u8>, Option<Vec<u8>>)> = spec
            .pieces
            .iter()
            .map(|(src_e, delim)| {
                let b = self.eval_raw_or_display_bytes(src_e);
                let d = match delim {
                    HirStringDelim::Size => None,
                    HirStringDelim::Pattern(pe) => Some(self.eval_raw_or_display_bytes(pe)),
                };
                (b, d)
            })
            .collect();
        let piece_refs: Vec<StringSourcePiece<'_>> = raw_pieces
            .iter()
            .map(|(b, d)| StringSourcePiece {
                bytes: b.as_slice(),
                delimiter: d
                    .as_deref()
                    .map_or(StringDelimiter::Size, StringDelimiter::Pattern),
            })
            .collect();

        let (slab, range, _) = self.resolve_place(&spec.into);
        let outcome = self
            .with_slab_range_mut(slab, range, |dst| {
                execute_string(&piece_refs, dst, &mut ptr_val)
            })
            .unwrap_or(StringFlowOutcome::Completed);

        if let Some(ptr_place) = &spec.pointer {
            let _ignored = self.store_single_numeric(
                ptr_place,
                &FixedDecimal::from_i64(ptr_val),
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
            );
        }
        outcome == StringFlowOutcome::Overflowed
    }

    /// Executes `UNSTRING ... INTO ...`, returning `true` if `ON OVERFLOW` triggered.
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirUnstringSpec`].
    fn exec_unstring_verb(&mut self, spec: &HirUnstringSpec) -> bool {
        let src_bytes = self.eval_raw_or_display_bytes(&HirExpr::Place(spec.source.clone()));
        let mut ptr_val = spec.pointer.as_ref().map_or(1_i64, |p| {
            let (d, _) = self.eval_decimal_expr(&HirExpr::Place(p.clone()));
            decimal_to_i64(&d)
        });
        let mut tally_val = spec.tallying.as_ref().map_or(0_i64, |t| {
            let (d, _) = self.eval_decimal_expr(&HirExpr::Place(t.clone()));
            decimal_to_i64(&d)
        });
        let raw_delims: Vec<(UnstringMatchMode, Vec<u8>)> = spec
            .delimiters
            .iter()
            .map(|(m, e)| {
                let mode = match m {
                    HirUnstringMode::Single => UnstringMatchMode::Single,
                    HirUnstringMode::AllRepeated => UnstringMatchMode::AllRepeated,
                };
                (mode, self.eval_raw_or_display_bytes(e))
            })
            .collect();
        let delim_refs: Vec<UnstringDelimSpec<'_>> = raw_delims
            .iter()
            .map(|(mode, pat)| UnstringDelimSpec {
                mode: *mode,
                pattern: pat.as_slice(),
            })
            .collect();

        let mut target_bufs: Vec<StagedUnstringSlot> = Vec::with_capacity(spec.targets.len());
        for t in &spec.targets {
            let (slab, range, into_desc) = self.resolve_place(&t.into);
            let into_buf = self.slab_bytes(slab).get(range).unwrap_or(&[]).to_vec();
            let delim_pair = t.delimiter_in.as_ref().map(|dp| {
                let (ds, dr, dd) = self.resolve_place(dp);
                (self.slab_bytes(ds).get(dr).unwrap_or(&[]).to_vec(), dd)
            });
            target_bufs.push(StagedUnstringSlot {
                into_buf,
                into_desc,
                delim_pair,
                count: 0,
            });
        }

        let outcome = {
            let mut slots: Vec<UnstringIntoSlot<'_>> = target_bufs
                .iter_mut()
                .map(|staged| UnstringIntoSlot {
                    into_buf: staged.into_buf.as_mut_slice(),
                    into_desc: &staged.into_desc,
                    delim_in: staged
                        .delim_pair
                        .as_mut()
                        .map(|(db, dd)| (db.as_mut_slice(), &*dd)),
                    count_out: Some(&mut staged.count),
                })
                .collect();
            execute_unstring(
                &src_bytes,
                &delim_refs,
                &mut slots,
                &mut ptr_val,
                &mut tally_val,
            )
            .unwrap_or(StringFlowOutcome::Overflowed)
        };

        for (t, staged) in spec.targets.iter().zip(target_bufs) {
            let (slab, range, _) = self.resolve_place(&t.into);
            let _copied: Option<()> =
                self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(&staged.into_buf));
            if let (Some(dp), Some((dbuf, _))) = (&t.delimiter_in, staged.delim_pair) {
                let (dslab, drange, _) = self.resolve_place(dp);
                let _dcopied: Option<()> =
                    self.with_slab_range_mut(dslab, drange, |dst| dst.copy_from_slice(&dbuf));
            }
            if let Some(cp) = &t.count_in {
                let _ignored = self.store_single_numeric(
                    cp,
                    &FixedDecimal::from_i64(staged.count),
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                );
            }
        }
        if let Some(pp) = &spec.pointer {
            let _ignored = self.store_single_numeric(
                pp,
                &FixedDecimal::from_i64(ptr_val),
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
            );
        }
        if let Some(tp) = &spec.tallying {
            let _ignored = self.store_single_numeric(
                tp,
                &FixedDecimal::from_i64(tally_val),
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
            );
        }
        outcome == StringFlowOutcome::Overflowed
    }

    /// Executes `INSPECT` (`TALLYING`, `REPLACING`, or `CONVERTING`).
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirInspectSpec`].
    fn exec_inspect_verb(&mut self, spec: &HirInspectSpec) {
        let (slab, range, target_desc) = self.resolve_place(&spec.target);
        let mut target_buf = self
            .slab_bytes(slab)
            .get(range.clone())
            .unwrap_or(&[])
            .to_vec();

        match &spec.action {
            HirInspectAction::Converting(conv) => {
                let from_b = self.eval_raw_or_display_bytes(&conv.from);
                let to_b = self.eval_raw_or_display_bytes(&conv.to);
                let aft_b = conv
                    .window
                    .after
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e));
                let bef_b = conv
                    .window
                    .before
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e));
                let cspec = InspectConvertSpec {
                    from: InspectOperand::Bytes(&from_b),
                    to: InspectOperand::Bytes(&to_b),
                    window: InspectWindowSpec {
                        after: aft_b.as_deref().map(InspectOperand::Bytes),
                        before: bef_b.as_deref().map(InspectOperand::Bytes),
                    },
                };
                execute_inspect_converting(&mut target_buf, Some(&target_desc), cspec);
                let _copied: Option<()> =
                    self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(&target_buf));
            }
            HirInspectAction::TallyAndReplace {
                counters,
                tallies,
                replaces,
            } => {
                self.exec_inspect_tally_and_replace(
                    slab,
                    range,
                    &target_desc,
                    &mut target_buf,
                    counters,
                    tallies,
                    replaces,
                );
            }
        }
    }

    /// Executes `INSPECT ... TALLYING ... REPLACING ...` against `target_buf` and commits deltas.
    ///
    /// # Arguments
    ///
    /// * `slab` - Target field's [`SlabSectionKind`].
    /// * `range` - Target field's byte range inside `slab`.
    /// * `target_desc` - Target field [`MoveFieldDesc`].
    /// * `target_buf` - Scratch copy of the target bytes.
    /// * `counters` - `TALLYING` counter places.
    /// * `tallies` - HIR `TALLYING` clauses.
    /// * `replaces` - HIR `REPLACING` clauses.
    #[expect(
        clippy::too_many_arguments,
        reason = "Internal INSPECT TALLYING/REPLACING helper updating target bytes and tally counters."
    )]
    fn exec_inspect_tally_and_replace(
        &mut self,
        slab: SlabSectionKind,
        range: Range<usize>,
        target_desc: &MoveFieldDesc,
        target_buf: &mut [u8],
        counters: &[HirPlace],
        tallies: &[coblang_hir::HirInspectTallyClause],
        replaces: &[coblang_hir::HirInspectReplaceClause],
    ) {
        let t_pats: Vec<StagedInspectTally> = tallies
            .iter()
            .map(|tc| StagedInspectTally {
                counter_slot: tc.counter_idx,
                kind: map_inspect_qual(tc.qualifier),
                pattern: tc
                    .pattern
                    .as_ref()
                    .map_or_default(|e| self.eval_raw_or_display_bytes(e)),
                after: tc
                    .window
                    .after
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
                before: tc
                    .window
                    .before
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
            })
            .collect();
        let r_pats: Vec<StagedInspectReplace> = replaces
            .iter()
            .map(|rc| StagedInspectReplace {
                kind: map_inspect_qual(rc.qualifier),
                pattern: rc
                    .pattern
                    .as_ref()
                    .map_or_default(|e| self.eval_raw_or_display_bytes(e)),
                by: self.eval_raw_or_display_bytes(&rc.by),
                after: rc
                    .window
                    .after
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
                before: rc
                    .window
                    .before
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
            })
            .collect();
        let t_clauses: Vec<InspectTallyClause<'_>> = t_pats
            .iter()
            .map(|st| InspectTallyClause {
                counter_slot: st.counter_slot,
                kind: st.kind,
                pattern: InspectOperand::Bytes(&st.pattern),
                window: InspectWindowSpec {
                    after: st.after.as_deref().map(InspectOperand::Bytes),
                    before: st.before.as_deref().map(InspectOperand::Bytes),
                },
            })
            .collect();
        let r_clauses: Vec<InspectReplaceClause<'_>> = r_pats
            .iter()
            .map(|sr| InspectReplaceClause {
                kind: sr.kind,
                pattern: InspectOperand::Bytes(&sr.pattern),
                by: InspectOperand::Bytes(&sr.by),
                window: InspectWindowSpec {
                    after: sr.after.as_deref().map(InspectOperand::Bytes),
                    before: sr.before.as_deref().map(InspectOperand::Bytes),
                },
            })
            .collect();

        let mut deltas = vec![0_i64; counters.len()];
        execute_inspect_tallying_and_replacing(
            target_buf,
            Some(target_desc),
            &t_clauses,
            &mut deltas,
            &r_clauses,
        );
        let _copied: Option<()> =
            self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(target_buf));
        for (c_place, delta) in counters.iter().zip(deltas) {
            if delta != 0 {
                let (cur, _) = self.eval_decimal_expr(&HirExpr::Place(c_place.clone()));
                let (sum, _) = cur.checked_add_infallible(&FixedDecimal::from_i64(delta));
                let _ignored = self.store_single_numeric(
                    c_place,
                    &sum,
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                );
            }
        }
    }

    /// Executes `JSON GENERATE dst FROM src`, returning `true` on overflow or exception.
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirJsonGenerateStmt`].
    fn exec_json_generate(&mut self, spec: &HirJsonGenerateStmt) -> bool {
        let root_opt = self
            .slabs
            .field(spec.source.item)
            .and_then(|src_entry| self.build_json_data_node(src_entry));
        let Some(root_node) = root_opt else {
            return true;
        };
        let mut opts = JsonGenerateOptions::new();
        for (item_id, ovr) in &spec.name_overrides {
            let mapping_opt = self
                .slabs
                .field(*item_id)
                .and_then(|f| CobolFieldName::try_new(&f.name).ok())
                .and_then(|fname| {
                    let ov_spec = match ovr {
                        HirMarkupNameOverride::Omitted => Some(NameOverride::Omitted),
                        HirMarkupNameOverride::Rename(alias) => {
                            NameOverride::try_rename(alias).ok()
                        }
                    }?;
                    Some(NameMapping::new(fname, ov_spec))
                });
            if let Some(mapping) = mapping_opt {
                opts = opts.with_name_mapping(mapping);
            }
        }

        let (dst_slab, dst_range, _) = self.resolve_place(&spec.destination);
        let outcome = self
            .with_slab_range_mut(dst_slab, dst_range, |buf| {
                json_generate_into_buffer(&root_node, &opts, buf).ok()
            })
            .flatten();
        outcome.is_none_or(|res| {
            if let Some(cnt_place) = &spec.count_in {
                let cnt_i64 = i64::try_from(res.count.get()).unwrap_or(0);
                let _ignored = self.store_single_numeric(
                    cnt_place,
                    &FixedDecimal::from_i64(cnt_i64),
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                );
            }
            res.json_code.raw() != 0
        })
    }

    /// Recursively constructs a [`DataNode`] hierarchy for `JSON GENERATE` from live slab bytes.
    ///
    /// # Arguments
    ///
    /// * `entry` - Root or child [`FieldSlabEntry`].
    fn build_json_data_node(&self, entry: &FieldSlabEntry) -> Option<DataNode> {
        CobolFieldName::try_new(&entry.name).ok().map(|fname| {
            if entry.children.is_empty() {
                let raw = self
                    .slab_bytes(entry.slab)
                    .get(entry.slab_offset..entry.slab_offset + entry.single_byte_size)
                    .unwrap_or(&[]);
                let (cat, val_str) = match entry.desc.category() {
                    DataCategory::Numeric | DataCategory::NumericEdited => {
                        let v = decode_numeric_field(raw, &entry.desc)
                            .unwrap_or(FixedDecimal::ZERO)
                            .to_string();
                        (ValueCategory::Numeric, v)
                    }
                    DataCategory::National | DataCategory::NationalEdited => {
                        let disp = format_field_for_display(raw, &entry.desc).unwrap_or_default();
                        (
                            ValueCategory::National,
                            String::from_utf8_lossy(&disp).into_owned(),
                        )
                    }
                    _ => {
                        let disp = format_field_for_display(raw, &entry.desc);
                        (
                            ValueCategory::Alphanumeric,
                            String::from_utf8_lossy(disp.as_deref().unwrap_or(raw)).into_owned(),
                        )
                    }
                };
                DataNode::elementary(fname, cat, val_str)
            } else {
                let kids: Vec<DataNode> = entry
                    .children
                    .iter()
                    .filter_map(|&cid| self.slabs.field(cid))
                    .filter(|centry| centry.name != "FILLER")
                    .filter_map(|centry| self.build_json_data_node(centry))
                    .collect();
                DataNode::group(fname, kids)
            }
        })
    }

    /// Executes `GO TO` (unconditional, `ALTER`-overridden, or `DEPENDING ON`).
    ///
    /// # Arguments
    ///
    /// * `targets` - Target `ProcedureId` vector.
    /// * `depending_on` - Optional 1-based selector expression.
    fn exec_goto(&mut self, targets: &[ProcedureId], depending_on: Option<&HirExpr>) {
        let chosen = depending_on.map_or_else(
            || {
                self.state
                    .current_proc_id
                    .and_then(|cur| self.state.alter_overrides.get(&cur).copied())
                    .or_else(|| targets.first().copied())
            },
            |sel_expr| {
                let (d, _) = self.eval_decimal_expr(sel_expr);
                let idx_1 = decimal_to_i64(&d);
                (idx_1 >= 1)
                    .then(|| usize::try_from(idx_1 - 1).ok())
                    .flatten()
                    .and_then(|i| targets.get(i).copied())
            },
        );

        if let Some(&(entry_pc, _, _)) = chosen.and_then(|pid| self.proc_directory.get(&pid)) {
            self.state.pc = entry_pc;
        } else {
            self.state.pc += 1;
        }
    }

    /// Executes in-memory table `SORT` over `spec` (enabling subsequent `SEARCH ALL` binary search!).
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirSortTableSpec`].
    fn exec_sort_table(&mut self, spec: &HirSortTableSpec) {
        let (slab, base_range, _) = self.resolve_place(&spec.table);
        let count = spec
            .count_odo
            .and_then(|odo_id| self.slabs.field(odo_id))
            .and_then(|f| {
                let raw = self
                    .slab_bytes(f.slab)
                    .get(f.slab_offset..f.slab_offset + f.single_byte_size)
                    .unwrap_or(&[]);
                decode_numeric_field(raw, &f.desc).ok()
            })
            .map_or(spec.max_count as usize, |d| {
                usize::try_from(decimal_to_i64(&d).max(0))
                    .unwrap_or(0)
                    .min(spec.max_count as usize)
            });
        let stride = (spec.stride as usize).max(1);
        let total_span = count.saturating_mul(stride);
        let start = base_range.start;
        let clamped_end = start
            .saturating_add(total_span)
            .min(self.slab_bytes(slab).len());
        let raw_table = self.slab_bytes(slab).get(start..clamped_end).unwrap_or(&[]);
        let mut elements: Vec<Vec<u8>> =
            raw_table.chunks_exact(stride).map(<[u8]>::to_vec).collect();
        let formatting = self
            .slabs
            .fields
            .first()
            .map_or(OverpunchDialect::AsciiGnu, |f| f.desc.overpunch);

        elements.sort_by(|a, b| compare_table_rows(a, b, &spec.keys, formatting));
        let _sorted: Option<()> = self.with_slab_range_mut(slab, start..clamped_end, |dst_table| {
            for (slot, row) in dst_table.chunks_exact_mut(stride).zip(elements.iter()) {
                slot.copy_from_slice(row);
            }
        });
    }

    // ========================================================================
    // Expression, Intrinsic, and Condition Evaluators
    // ========================================================================

    /// Evaluates `expr` as an exact `(FixedDecimal, had_size_or_div_zero_error)` pair.
    ///
    /// # Arguments
    ///
    /// * `expr` - Arithmetic or scalar [`HirExpr`].
    fn eval_decimal_expr(&self, expr: &HirExpr) -> (FixedDecimal, bool) {
        match expr {
            HirExpr::Place(pl) => {
                let (slab, range, field_desc) = self.resolve_place(pl);
                let bytes = self.slab_bytes(slab).get(range).unwrap_or(&[]);
                (
                    decode_numeric_field(bytes, &field_desc).unwrap_or(FixedDecimal::ZERO),
                    false,
                )
            }
            HirExpr::LengthOf(pl) => {
                let (_, r, _) = self.resolve_place(pl);
                let len = i64::try_from(r.len()).unwrap_or(0);
                (FixedDecimal::from_i64(len), false)
            }
            HirExpr::AddressOf(pl) => {
                let (_, r, _) = self.resolve_place(pl);
                let addr = 0x1000_0000_i64.saturating_add(i64::try_from(r.start).unwrap_or(0));
                (FixedDecimal::from_i64(addr), false)
            }
            HirExpr::Const { value, .. } => match value {
                HirConstValue::Decimal { text, scale, sign } => (
                    parse_hir_const_decimal(*text, *scale, *sign, &self.interner),
                    false,
                ),
                HirConstValue::Float(sym) => {
                    let raw = self.interner.resolve_original(*sym).unwrap_or("0");
                    (
                        FixedDecimal::parse_str(raw).unwrap_or(FixedDecimal::ZERO),
                        false,
                    )
                }
                HirConstValue::Bytes(b) | HirConstValue::Utf8Bytes(b) => {
                    let s = String::from_utf8_lossy(b);
                    (
                        FixedDecimal::parse_str(&s).unwrap_or(FixedDecimal::ZERO),
                        false,
                    )
                }
                HirConstValue::Figurative(_) | HirConstValue::NationalBytes(_) => {
                    (FixedDecimal::ZERO, false)
                }
            },
            HirExpr::Neg(inner) => {
                let (v, err) = self.eval_decimal_expr(inner);
                (v.negated(), err)
            }
            HirExpr::Binary { op, lhs, rhs, .. } => self.eval_binary_decimal(*op, lhs, rhs),
            HirExpr::CallFunction { args, .. } => args
                .first()
                .map_or((FixedDecimal::ZERO, false), |a| self.eval_decimal_expr(a)),
            HirExpr::M12Call(call) => (self.eval_m12_numeric(call), false),
            HirExpr::M20(_) => (FixedDecimal::ZERO, false),
        }
    }

    /// Evaluates a binary arithmetic/bitwise [`HirBinOp`].
    ///
    /// # Arguments
    ///
    /// * `op` - Binary operator.
    /// * `lhs` - Left operand expression.
    /// * `rhs` - Right operand expression.
    fn eval_binary_decimal(
        &self,
        op: HirBinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> (FixedDecimal, bool) {
        let (l_val, l_err) = self.eval_decimal_expr(lhs);
        let (r_val, r_err) = self.eval_decimal_expr(rhs);
        if l_err || r_err {
            return (FixedDecimal::ZERO, true);
        }
        match op {
            HirBinOp::Add => {
                let (res, st) = l_val.checked_add_infallible(&r_val);
                (res, st.is_error())
            }
            HirBinOp::Sub => {
                let (res, st) = l_val.checked_sub_infallible(&r_val);
                (res, st.is_error())
            }
            HirBinOp::Mul => {
                let (res, st) = l_val.checked_mul_infallible(&r_val);
                (res, st.is_error())
            }
            HirBinOp::Div => {
                if r_val.is_zero() {
                    return (FixedDecimal::ZERO, true);
                }
                l_val
                    .checked_div(&r_val, 18, RoundingMode::NearestAwayFromZero)
                    .map_or((FixedDecimal::ZERO, true), |(q, st)| (q, st.is_error()))
            }
            HirBinOp::Pow => {
                let exp_i = decimal_to_i64(&r_val);
                if exp_i < 0 {
                    return (FixedDecimal::ZERO, false);
                }
                let mut acc = FixedDecimal::from_i64(1);
                for _ in 0..exp_i.min(64) {
                    let (p, st) = acc.checked_mul_infallible(&l_val);
                    if st.is_error() {
                        return (FixedDecimal::ZERO, true);
                    }
                    acc = p;
                }
                (acc, false)
            }
            HirBinOp::BitAnd | HirBinOp::BitOr | HirBinOp::BitXor => {
                let li = decimal_to_i64(&l_val);
                let ri = decimal_to_i64(&r_val);
                let out = match op {
                    HirBinOp::BitAnd => li & ri,
                    HirBinOp::BitOr => li | ri,
                    _ => li ^ ri,
                };
                (FixedDecimal::from_i64(out), false)
            }
            HirBinOp::BitShiftLeft
            | HirBinOp::BitShiftRight
            | HirBinOp::BitRotateLeft
            | HirBinOp::BitRotateRight => {
                let li = u64::from_ne_bytes(decimal_to_i64(&l_val).to_ne_bytes());
                let sh = u32::try_from(decimal_to_i64(&r_val).clamp(0, 63)).unwrap_or(0);
                let out_u = match op {
                    HirBinOp::BitShiftLeft => li << sh,
                    HirBinOp::BitShiftRight => li >> sh,
                    HirBinOp::BitRotateLeft => li.rotate_left(sh),
                    _ => li.rotate_right(sh),
                };
                (
                    FixedDecimal::from_i64(i64::from_ne_bytes(out_u.to_ne_bytes())),
                    false,
                )
            }
            HirBinOp::Concat => (FixedDecimal::ZERO, false),
        }
    }

    /// Evaluates `expr` into formatted human-readable `DISPLAY` bytes.
    ///
    /// # Arguments
    ///
    /// * `expr` - Source [`HirExpr`].
    fn eval_display_bytes(&self, expr: &HirExpr) -> Vec<u8> {
        match expr {
            HirExpr::Place(pl) => {
                let (slab, range, field_desc) = self.resolve_place(pl);
                let raw = self.slab_bytes(slab).get(range).unwrap_or(&[]);
                let disp = format_field_for_display(raw, &field_desc);
                disp.as_deref().unwrap_or(raw).to_vec()
            }
            HirExpr::Const { value, .. } => self.const_to_display_bytes(value),
            HirExpr::Binary {
                op: HirBinOp::Concat,
                lhs,
                rhs,
                ..
            } => {
                let a = self.eval_display_bytes(lhs);
                let b = self.eval_display_bytes(rhs);
                str_concatenate(&[a.as_slice(), b.as_slice()])
            }
            HirExpr::CallFunction { args, .. } => {
                args.first().map_or_default(|a| self.eval_display_bytes(a))
            }
            HirExpr::M12Call(call) => self.eval_m12_bytes(call),
            _ => {
                let (val, _) = self.eval_decimal_expr(expr);
                val.to_string().into_bytes()
            }
        }
    }

    /// Evaluates `expr` into raw un-edited storage bytes (for `STRING`, `UNSTRING`, `INSPECT`).
    ///
    /// # Arguments
    ///
    /// * `expr` - Source [`HirExpr`].
    fn eval_raw_or_display_bytes(&self, expr: &HirExpr) -> Vec<u8> {
        if let HirExpr::Place(pl) = expr {
            let (slab, range, _) = self.resolve_place(pl);
            return self.slab_bytes(slab).get(range).unwrap_or(&[]).to_vec();
        }
        self.eval_display_bytes(expr)
    }

    /// Formats a [`HirConstValue`] into display output bytes.
    ///
    /// # Arguments
    ///
    /// * `val` - Constant literal value.
    fn const_to_display_bytes(&self, val: &HirConstValue) -> Vec<u8> {
        match val {
            HirConstValue::Bytes(b)
            | HirConstValue::Utf8Bytes(b)
            | HirConstValue::NationalBytes(b) => b.clone(),
            HirConstValue::Decimal { text, scale, sign } => {
                parse_hir_const_decimal(*text, *scale, *sign, &self.interner)
                    .to_string()
                    .into_bytes()
            }
            HirConstValue::Float(sym) => self
                .interner
                .resolve_original(*sym)
                .unwrap_or("0")
                .as_bytes()
                .to_vec(),
            HirConstValue::Figurative(fig) => match fig {
                HirFigurative::Zero => vec![b'0'],
                HirFigurative::Space => vec![b' '],
                HirFigurative::Quote => vec![b'"'],
                HirFigurative::HighValue => vec![0xFF],
                HirFigurative::LowValue | HirFigurative::Null => vec![0x00],
                HirFigurative::All(pat) => pat.clone(),
            },
        }
    }

    /// Evaluates a typechecked [`coblang_hir::HirM12FunctionCall`] returning a [`FixedDecimal`].
    ///
    /// # Arguments
    ///
    /// * `call` - Lowered M12 intrinsic call.
    fn eval_m12_numeric(&self, call: &coblang_hir::HirM12FunctionCall) -> FixedDecimal {
        let exprs = self.extract_m12_scalar_decimals(&call.args);
        let first = exprs.first().copied().unwrap_or(FixedDecimal::ZERO);
        let second = exprs.get(1).copied().unwrap_or(FixedDecimal::from_i64(1));
        if let HirM12Callee::Intrinsic { abi_code } = call.callee {
            match abi_code {
                x if x == IntrinsicId::Abs as u16 => math_abs(&first),
                x if x == IntrinsicId::Sign as u16 => math_sign(&first),
                x if x == IntrinsicId::Sqrt as u16 => {
                    math_sqrt(&first).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Factorial as u16 => {
                    math_factorial(&first).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Mod as u16 => {
                    math_mod(&first, &second).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Rem as u16 => {
                    math_rem(&first, &second).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Max as u16 => stats_max(&exprs).unwrap_or(first),
                x if x == IntrinsicId::Min as u16 => stats_min(&exprs).unwrap_or(first),
                x if x == IntrinsicId::Sum as u16 => {
                    stats_sum(&exprs).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Mean as u16 => {
                    stats_mean(&exprs).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::ByteLength as u16 => {
                    let b = self.first_m12_bytes(&call.args);
                    FixedDecimal::from_i64(i64::try_from(str_byte_length(&b)).unwrap_or(0))
                }
                x if x == IntrinsicId::Length as u16 => {
                    let b = self.first_m12_bytes(&call.args);
                    let n = str_length(MeasuredItem::Alphanumeric(&b));
                    FixedDecimal::from_i64(i64::try_from(n).unwrap_or(0))
                }
                _ => first,
            }
        } else {
            first
        }
    }

    /// Evaluates a typechecked [`coblang_hir::HirM12FunctionCall`] returning character bytes.
    ///
    /// # Arguments
    ///
    /// * `call` - Lowered M12 intrinsic call.
    fn eval_m12_bytes(&self, call: &coblang_hir::HirM12FunctionCall) -> Vec<u8> {
        if let HirM12Callee::Intrinsic { abi_code } = call.callee {
            let b = self.first_m12_bytes(&call.args);
            match abi_code {
                x if x == IntrinsicId::Trim as u16 => return str_trim(&b, IntrTrimDir::Both, None),
                x if x == IntrinsicId::UpperCase as u16 => return str_upper_case(&b),
                x if x == IntrinsicId::LowerCase as u16 => return str_lower_case(&b),
                x if x == IntrinsicId::Reverse as u16 => return str_reverse(&b),
                x if x == IntrinsicId::Concatenate as u16 => {
                    let parts: Vec<Vec<u8>> = call
                        .args
                        .iter()
                        .filter_map(|a| self.eval_m12_arg_bytes(a))
                        .collect();
                    let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
                    return str_concatenate(&refs);
                }
                _ => {}
            }
        }
        self.eval_m12_numeric(call).to_string().into_bytes()
    }

    /// Extracts evaluated [`FixedDecimal`] series (expanding `ALL` table slices!) from `args`.
    ///
    /// # Arguments
    ///
    /// * `args` - M12 argument list.
    fn extract_m12_scalar_decimals(&self, args: &[HirM12Arg]) -> Vec<FixedDecimal> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            match arg {
                HirM12Arg::Expr(e) => out.push(self.eval_decimal_expr(e).0),
                HirM12Arg::RawStoragePlace(p) => {
                    out.push(self.eval_decimal_expr(&HirExpr::Place(p.clone())).0);
                }
                HirM12Arg::TableSlice(ts) => {
                    let (slab, base_r, field_desc) = self.resolve_place(&ts.base_place);
                    for (bound, stride) in ts.varying_dims.iter().take(1) {
                        let cnt = match bound {
                            coblang_hir::HirSliceBound::StaticCount(n) => *n as usize,
                            coblang_hir::HirSliceBound::DynamicOdo {
                                dep_place,
                                max_occurs,
                            } => {
                                let (d, _) =
                                    self.eval_decimal_expr(&HirExpr::Place(dep_place.clone()));
                                usize::try_from(decimal_to_i64(&d).max(0))
                                    .unwrap_or(0)
                                    .min(*max_occurs as usize)
                            }
                        };
                        let elem_len = base_r.len();
                        for idx in 0..cnt {
                            let off = base_r.start + idx * (*stride as usize);
                            let raw = self
                                .slab_bytes(slab)
                                .get(off..off + elem_len)
                                .unwrap_or(&[]);
                            out.push(
                                decode_numeric_field(raw, &field_desc)
                                    .unwrap_or(FixedDecimal::ZERO),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Evaluates one [`HirM12Arg`] into byte representation when scalar/place.
    ///
    /// # Arguments
    ///
    /// * `arg` - M12 intrinsic argument.
    fn eval_m12_arg_bytes(&self, arg: &HirM12Arg) -> Option<Vec<u8>> {
        match arg {
            HirM12Arg::Expr(e) => Some(self.eval_raw_or_display_bytes(e)),
            HirM12Arg::RawStoragePlace(p) => {
                Some(self.eval_raw_or_display_bytes(&HirExpr::Place(p.clone())))
            }
            _ => None,
        }
    }

    /// Extracts the raw byte slice of the first argument in `args`.
    ///
    /// # Arguments
    ///
    /// * `args` - M12 argument slice.
    fn first_m12_bytes(&self, args: &[HirM12Arg]) -> Vec<u8> {
        args.first()
            .and_then(|a| self.eval_m12_arg_bytes(a))
            .unwrap_or_default()
    }

    /// Evaluates a canonical boolean [`HirCondition`].
    ///
    /// # Arguments
    ///
    /// * `cond` - Desugared [`HirCondition`].
    fn eval_condition(&self, cond: &HirCondition) -> bool {
        match cond {
            HirCondition::BoolConst(HirTruthValue::True) => true,
            HirCondition::BoolConst(HirTruthValue::False) | HirCondition::Omitted { .. } => false,
            HirCondition::Not(inner) => !self.eval_condition(inner),
            HirCondition::And(a, b) => self.eval_condition(a) && self.eval_condition(b),
            HirCondition::Or(a, b) => self.eval_condition(a) || self.eval_condition(b),
            HirCondition::Xor(a, b) => self.eval_condition(a) ^ self.eval_condition(b),
            HirCondition::Switch {
                switch_index,
                expected,
            } => {
                let is_on = ((self.state.switch_bits >> u32::from(*switch_index)) & 1) == 1;
                is_on == (*expected == HirTruthValue::True)
            }
            HirCondition::ClassCheck { expr, class_name } => {
                self.eval_class_check(expr, *class_name)
            }
            HirCondition::Compare { op, lhs, rhs } => self.eval_compare(*op, lhs, rhs),
        }
    }

    /// Evaluates `IS NUMERIC` / `IS ALPHABETIC*` class conditions, honoring pre-COBOL-85 rules.
    ///
    /// # Arguments
    ///
    /// * `expr` - Subject [`HirExpr`].
    /// * `class_sym` - Class name [`SymbolId`].
    fn eval_class_check(&self, expr: &HirExpr, class_sym: SymbolId) -> bool {
        let cname = self
            .interner
            .resolve_canonical(class_sym)
            .unwrap_or("NUMERIC");
        if cname == "NUMERIC" {
            if let HirExpr::Place(pl) = expr {
                let (slab, range, field_desc) = self.resolve_place(pl);
                let raw = self.slab_bytes(slab).get(range).unwrap_or(&[]);
                return check_field_is_numeric(raw, &field_desc, self.packed_sign_policy);
            }
            let b = self.eval_raw_or_display_bytes(expr);
            return !b.is_empty() && b.iter().all(u8::is_ascii_digit);
        }
        let raw = self.eval_raw_or_display_bytes(expr);
        match cname {
            "ALPHABETIC-UPPER" => raw.iter().all(|&b| b.is_ascii_uppercase() || b == b' '),
            "ALPHABETIC-LOWER" => raw.iter().all(|&b| b.is_ascii_lowercase() || b == b' '),
            _ if self.dialect.is_pre_cobol85() => {
                raw.iter().all(|&b| b.is_ascii_uppercase() || b == b' ')
            }
            _ => raw.iter().all(|&b| b.is_ascii_alphabetic() || b == b' '),
        }
    }

    /// Evaluates relational comparison `lhs op rhs` (numeric vs space-padded alphanumeric).
    ///
    /// # Arguments
    ///
    /// * `op` - Relational operator.
    /// * `lhs` - Left operand.
    /// * `rhs` - Right operand.
    fn eval_compare(&self, op: HirRelOp, lhs: &HirExpr, rhs: &HirExpr) -> bool {
        let ord = if expr_is_numeric_valued(lhs) && expr_is_numeric_valued(rhs) {
            let (lv, _) = self.eval_decimal_expr(lhs);
            let (rv, _) = self.eval_decimal_expr(rhs);
            lv.cmp_numeric(&rv)
        } else {
            let lb = self.eval_compare_alpha_bytes(lhs);
            let rb = self.eval_compare_alpha_bytes(rhs);
            compare_space_padded(&lb, &rb)
        };
        let rt_op = match op {
            HirRelOp::Eq => RelCmpOp::Eq,
            HirRelOp::Ne => RelCmpOp::Ne,
            HirRelOp::Lt => RelCmpOp::Lt,
            HirRelOp::Le => RelCmpOp::Le,
            HirRelOp::Gt => RelCmpOp::Gt,
            HirRelOp::Ge => RelCmpOp::Ge,
        };
        rt_op.matches_ordering(ord)
    }

    /// Evaluates `expr` as character bytes for non-numeric comparisons, expanding figurative constants.
    ///
    /// # Arguments
    ///
    /// * `expr` - Compared operand [`HirExpr`].
    fn eval_compare_alpha_bytes(&self, expr: &HirExpr) -> Vec<u8> {
        self.eval_raw_or_display_bytes(expr)
    }

    /// Formats all user Data Division items into hierarchical [`WatchVariable`] snapshots.
    fn collect_watch_variables(&self) -> Vec<WatchVariable> {
        let mut out = Vec::with_capacity(self.slabs.fields.len());
        for (idx, field) in self.slabs.fields.iter().enumerate() {
            if field.is_special_register {
                continue;
            }
            let depth = self.field_depths.get(idx).copied().unwrap_or(0);
            let end = field.slab_offset.saturating_add(field.total_byte_size);
            let raw = self
                .slab_bytes(field.slab)
                .get(field.slab_offset..end)
                .unwrap_or(&[]);
            let elem_raw = raw
                .get(..raw.len().min(field.single_byte_size))
                .unwrap_or(raw);

            let disp = format_field_for_display(elem_raw, &field.desc);
            let display_value =
                String::from_utf8_lossy(disp.as_deref().unwrap_or(elem_raw)).into_owned();
            let numeric_value = match field.desc.category() {
                DataCategory::Numeric | DataCategory::NumericEdited => {
                    decode_numeric_field(elem_raw, &field.desc)
                        .ok()
                        .map(|d| d.to_string())
                }
                _ => None,
            };
            let raw_hex = format_spaced_hex(raw, 64);

            out.push(WatchVariable {
                name: field.name.clone(),
                level: field.level,
                depth,
                section: field.slab.section_label(),
                pic_and_usage: format!("{} {}", field.usage_label, field.pic_summary),
                byte_offset: field.slab_offset,
                byte_size: field.total_byte_size,
                display_value,
                numeric_value,
                raw_hex,
            });
        }
        out
    }
}

// ============================================================================
// Staged String/Inspect Scratch Buffers, Bytecode Compiler, & Pure Helpers
// ============================================================================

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

impl BytecodeBuilder<'_> {
    /// Allocates a fresh jump label ID initialized to PC `0`.
    fn new_label(&mut self) -> usize {
        let id = self.label_pcs.len();
        self.label_pcs.push(0);
        id
    }

    /// Binds `label_id` to the current instruction cursor (`self.insns.len()`).
    ///
    /// # Arguments
    ///
    /// * `label_id` - Label allocated by [`Self::new_label`].
    fn bind_label(&mut self, label_id: usize) {
        let pc = self.insns.len();
        let _updated: Option<()> = self.label_pcs.get_mut(label_id).map(|slot| *slot = pc);
    }

    /// Emits an unconditional [`DebugInsn::InternalJump`] to `target_label`.
    ///
    /// # Arguments
    ///
    /// * `target_label` - Destination label ID.
    /// * `line` - Enclosing 1-based source line.
    fn emit_jump(&mut self, target_label: usize, line: LineNumber) {
        self.insns
            .push(DebugInsn::InternalJump { target_label, line });
    }

    /// Resolves a [`SourceSpan`] to its 1-based [`LineNumber`], falling back to `fallback`.
    ///
    /// # Arguments
    ///
    /// * `span` - HIR [`SourceSpan`].
    /// * `fallback` - Enclosing [`LineNumber`].
    fn span_line(&self, span: SourceSpan, fallback: LineNumber) -> LineNumber {
        self.source_map
            .resolve_span(span)
            .map_or(fallback, |loc| loc.line)
    }

    /// Compiles a slice of [`HirStmt`]s into `self.insns`.
    ///
    /// # Arguments
    ///
    /// * `stmts` - Slice of HIR statements.
    /// * `flow` - Active enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_stmts(&mut self, stmts: &[HirStmt], flow: FlowTargets, fallback_line: LineNumber) {
        for stmt in stmts {
            self.compile_single_stmt(stmt, flow, fallback_line);
        }
    }

    /// Compiles one [`HirStmt`] into flat [`DebugInsn`] operations.
    ///
    /// # Arguments
    ///
    /// * `stmt` - Statement to compile.
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_single_stmt(
        &mut self,
        stmt: &HirStmt,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        match stmt {
            HirStmt::Sentence { body, span } => {
                self.compile_sentence_stmt(body, *span, flow, fallback_line);
            }
            HirStmt::Move { src, dst, span } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::Move {
                        src: src.clone(),
                        dst: dst.clone(),
                    }),
                    line: ln,
                });
            }
            HirStmt::AssignArith {
                targets,
                expr,
                on_size_error,
                not_on_size_error,
                span,
            } => self.compile_assign_arith_stmt(
                targets,
                expr,
                on_size_error,
                not_on_size_error,
                *span,
                flow,
                fallback_line,
            ),
            HirStmt::DivideRemainder(spec) => {
                self.compile_divide_rem_stmt(spec, flow, fallback_line);
            }
            HirStmt::Display {
                operands,
                device,
                advancing,
                span,
            }
            | HirStmt::DisplayGuarded {
                operands,
                device,
                advancing,
                span,
                ..
            } => self.compile_display_stmt(operands, *device, *advancing, *span, fallback_line),
            HirStmt::If {
                cond,
                then_body,
                else_body,
                span,
            } => self.compile_if_stmt(cond, then_body, else_body, *span, flow, fallback_line),
            HirStmt::Loop {
                kind,
                test_before,
                until,
                body,
                cycle_step,
                span,
            } => self.compile_loop_stmt(
                *kind,
                *test_before,
                until,
                body,
                cycle_step,
                *span,
                flow,
                fallback_line,
            ),
            HirStmt::PerformRange {
                start_proc,
                end_proc,
                span,
            } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::PerformCall {
                        start_proc: *start_proc,
                        end_proc: *end_proc,
                        call_line: ln,
                    }),
                    line: ln,
                });
            }
            HirStmt::FlowExit { kind, span } => {
                self.compile_flow_exit_stmt(*kind, *span, flow, fallback_line);
            }
            HirStmt::StringVerb(spec) => self.compile_string_verb_stmt(spec, flow, fallback_line),
            HirStmt::Unstring(spec) => self.compile_unstring_stmt(spec, flow, fallback_line),
            HirStmt::Inspect(spec) => {
                let ln = self.span_line(spec.span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::InspectScan { spec: spec.clone() }),
                    line: ln,
                });
            }
            HirStmt::M20(m20) => self.compile_m20_stmt(m20, flow, fallback_line),
            other => self.compile_jump_or_misc_stmt(other, fallback_line),
        }
    }

    /// Compiles a COBOL sentence wrapper (`NEXT SENTENCE` scope).
    ///
    /// # Arguments
    ///
    /// * `body` - Inner statements.
    /// * `span` - Sentence [`SourceSpan`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_sentence_stmt(
        &mut self,
        body: &[HirStmt],
        span: SourceSpan,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(span, fallback_line);
        let end_lbl = self.new_label();
        let sub_flow = FlowTargets {
            next_sentence: Some(end_lbl),
            ..flow
        };
        self.compile_stmts(body, sub_flow, ln);
        self.bind_label(end_lbl);
    }

    /// Compiles a `DISPLAY` statement.
    ///
    /// # Arguments
    ///
    /// * `operands` - Displayed operand expressions.
    /// * `device` - Output [`HirDisplayDevice`].
    /// * `advancing` - Line [`HirAdvancing`].
    /// * `span` - Statement [`SourceSpan`].
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_display_stmt(
        &mut self,
        operands: &[HirExpr],
        device: HirDisplayDevice,
        advancing: HirAdvancing,
        span: SourceSpan,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(span, fallback_line);
        self.insns.push(DebugInsn::ExecStmt {
            stmt: Box::new(FlattenedStmt::Display {
                operands: operands.to_vec(),
                device,
                advancing,
            }),
            line: ln,
        });
    }

    /// Compiles an `EXIT PARAGRAPH` / `EXIT SECTION` / `EXIT PERFORM` / `NEXT SENTENCE` jump.
    ///
    /// # Arguments
    ///
    /// * `kind` - Exit target kind.
    /// * `span` - Statement [`SourceSpan`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_flow_exit_stmt(
        &mut self,
        kind: HirFlowExitKind,
        span: SourceSpan,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(span, fallback_line);
        let target_opt = match kind {
            HirFlowExitKind::ExitParagraph => flow.para_return,
            HirFlowExitKind::ExitSection => flow.sec_return,
            HirFlowExitKind::ExitPerformBreak => flow.loop_break,
            HirFlowExitKind::ExitPerformCycle => flow.loop_cycle,
            HirFlowExitKind::NextSentence => flow.next_sentence,
        };
        if let Some(lbl) = target_opt {
            self.emit_jump(lbl, ln);
        }
    }

    /// Compiles `Initialize`, `Jump`, `Alter`, `SetSwitch`, `SortTable`, `Return`, and fallback statements.
    ///
    /// # Arguments
    ///
    /// * `stmt` - Statement to compile.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_jump_or_misc_stmt(&mut self, stmt: &HirStmt, fallback_line: LineNumber) {
        match stmt {
            HirStmt::Initialize { targets, span, .. } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::Initialize {
                        targets: targets.clone(),
                    }),
                    line: ln,
                });
            }
            HirStmt::Jump {
                targets,
                depending_on,
                span,
            } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::GotoProc {
                        targets: targets.clone(),
                        depending_on: depending_on.clone(),
                    }),
                    line: ln,
                });
            }
            HirStmt::Alter { pairs, span } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::AlterProc {
                        pairs: pairs.clone(),
                    }),
                    line: ln,
                });
            }
            HirStmt::SetSwitch {
                switch_index,
                state,
                span,
            } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::SetSwitchState {
                        switch_index: *switch_index,
                        turn_on: *state == HirTruthValue::True,
                    }),
                    line: ln,
                });
            }
            HirStmt::SortTable(spec) => {
                let ln = self.span_line(spec.span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::SortTableInMem { spec: spec.clone() }),
                    line: ln,
                });
            }
            HirStmt::Return { code, span, .. } => {
                let ln = self.span_line(*span, fallback_line);
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::Terminate { code: code.clone() }),
                    line: ln,
                });
            }
            _ => {
                self.insns.push(DebugInsn::ExecStmt {
                    stmt: Box::new(FlattenedStmt::NoopStmt),
                    line: fallback_line,
                });
            }
        }
    }

    /// Compiles `AssignArith` and its optional `ON SIZE ERROR` / `NOT ON SIZE ERROR` handlers.
    ///
    /// # Arguments
    ///
    /// * `targets` - Target `(HirPlace, HirRounding)` pairs.
    /// * `expr` - Evaluated expression.
    /// * `on_size_error` - `ON SIZE ERROR` statements.
    /// * `not_on_size_error` - `NOT ON SIZE ERROR` statements.
    /// * `span` - Statement [`SourceSpan`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    #[expect(
        clippy::too_many_arguments,
        reason = "Internal AssignArith bytecode compiler forwarding unpacked HIR fields."
    )]
    fn compile_assign_arith_stmt(
        &mut self,
        targets: &[(HirPlace, HirRounding)],
        expr: &HirExpr,
        on_size_error: &[HirStmt],
        not_on_size_error: &[HirStmt],
        span: SourceSpan,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(span, fallback_line);
        let has_handler = !on_size_error.is_empty() || !not_on_size_error.is_empty();
        if has_handler {
            let err_lbl = self.new_label();
            let ok_lbl = self.new_label();
            let join_lbl = self.new_label();
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::AssignArith {
                    targets: targets.to_vec(),
                    expr: expr.clone(),
                    has_handler: true,
                    on_size_label: err_lbl,
                    not_on_size_label: ok_lbl,
                }),
                line: ln,
            });
            self.bind_label(err_lbl);
            self.compile_stmts(on_size_error, flow, ln);
            self.emit_jump(join_lbl, ln);
            self.bind_label(ok_lbl);
            self.compile_stmts(not_on_size_error, flow, ln);
            self.bind_label(join_lbl);
        } else {
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::AssignArith {
                    targets: targets.to_vec(),
                    expr: expr.clone(),
                    has_handler: false,
                    on_size_label: 0,
                    not_on_size_label: 0,
                }),
                line: ln,
            });
        }
    }

    /// Compiles `DivideRemainder` and its optional `ON SIZE ERROR` / `NOT ON SIZE ERROR` handlers.
    ///
    /// # Arguments
    ///
    /// * `spec` - Boxed [`HirDivideRemainderSpec`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_divide_rem_stmt(
        &mut self,
        spec: &HirDivideRemainderSpec,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(spec.span, fallback_line);
        let has_handler = !spec.on_size_error.is_empty() || !spec.not_on_size_error.is_empty();
        if has_handler {
            let err_lbl = self.new_label();
            let ok_lbl = self.new_label();
            let join_lbl = self.new_label();
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::DivideRem {
                    spec: Box::new(spec.clone()),
                    has_handler: true,
                    on_size_label: err_lbl,
                    not_on_size_label: ok_lbl,
                }),
                line: ln,
            });
            self.bind_label(err_lbl);
            self.compile_stmts(&spec.on_size_error, flow, ln);
            self.emit_jump(join_lbl, ln);
            self.bind_label(ok_lbl);
            self.compile_stmts(&spec.not_on_size_error, flow, ln);
            self.bind_label(join_lbl);
        } else {
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::DivideRem {
                    spec: Box::new(spec.clone()),
                    has_handler: false,
                    on_size_label: 0,
                    not_on_size_label: 0,
                }),
                line: ln,
            });
        }
    }

    /// Compiles an `IF ... THEN ... ELSE ...` statement.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition predicate.
    /// * `then_body` - `THEN` statements.
    /// * `else_body` - `ELSE` statements.
    /// * `span` - Statement [`SourceSpan`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_if_stmt(
        &mut self,
        cond: &HirCondition,
        then_body: &[HirStmt],
        else_body: &[HirStmt],
        span: SourceSpan,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(span, fallback_line);
        let false_lbl = self.new_label();
        self.insns.push(DebugInsn::ExecStmt {
            stmt: Box::new(FlattenedStmt::BranchCond {
                cond: cond.clone(),
                target_label: false_lbl,
                jump_when: false,
            }),
            line: ln,
        });
        self.compile_stmts(then_body, flow, ln);
        if else_body.is_empty() {
            self.bind_label(false_lbl);
        } else {
            let end_lbl = self.new_label();
            self.emit_jump(end_lbl, ln);
            self.bind_label(false_lbl);
            self.compile_stmts(else_body, flow, ln);
            self.bind_label(end_lbl);
        }
    }

    /// Compiles a `PERFORM UNTIL` / `PERFORM VARYING` / `SEARCH` [`HirStmt::Loop`].
    ///
    /// # Arguments
    ///
    /// * `kind` - Loop kind (`UserPerform` vs `InternalDesugared`).
    /// * `test_before` - Loop condition timing (`Before` vs `After`).
    /// * `until` - Termination condition.
    /// * `body` - Loop body statements.
    /// * `cycle_step` - Cycle increment statements.
    /// * `span` - Statement [`SourceSpan`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    #[expect(
        clippy::too_many_arguments,
        reason = "Internal Loop bytecode compiler forwarding unpacked HIR loop fields."
    )]
    fn compile_loop_stmt(
        &mut self,
        kind: HirLoopKind,
        test_before: HirLoopTest,
        until: &HirCondition,
        body: &[HirStmt],
        cycle_step: &[HirStmt],
        span: SourceSpan,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(span, fallback_line);
        let hdr_lbl = self.new_label();
        let step_lbl = self.new_label();
        let exit_lbl = self.new_label();
        let loop_flow = FlowTargets {
            loop_break: if kind == HirLoopKind::UserPerform {
                Some(exit_lbl)
            } else {
                flow.loop_break
            },
            loop_cycle: Some(step_lbl),
            ..flow
        };
        self.bind_label(hdr_lbl);
        if test_before == HirLoopTest::Before {
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::BranchCond {
                    cond: until.clone(),
                    target_label: exit_lbl,
                    jump_when: true,
                }),
                line: ln,
            });
        }
        self.compile_stmts(body, loop_flow, ln);
        self.bind_label(step_lbl);
        if test_before == HirLoopTest::After {
            self.insns.push(DebugInsn::InternalCondJump {
                cond: Box::new(until.clone()),
                jump_when: true,
                target_label: exit_lbl,
                line: ln,
            });
        }
        self.compile_stmts(cycle_step, loop_flow, ln);
        self.emit_jump(hdr_lbl, ln);
        self.bind_label(exit_lbl);
    }

    /// Compiles a `STRING ... INTO ...` statement.
    ///
    /// # Arguments
    ///
    /// * `spec` - `STRING` specification.
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_string_verb_stmt(
        &mut self,
        spec: &HirStringSpec,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(spec.span, fallback_line);
        let overflow_lbl = self.new_label();
        let normal_lbl = self.new_label();
        let join_lbl = self.new_label();
        self.insns.push(DebugInsn::ExecStmt {
            stmt: Box::new(FlattenedStmt::StringConcat {
                spec: Box::new(spec.clone()),
                overflow_label: overflow_lbl,
                not_overflow_label: normal_lbl,
            }),
            line: ln,
        });
        self.bind_label(overflow_lbl);
        self.compile_stmts(&spec.on_overflow, flow, ln);
        self.emit_jump(join_lbl, ln);
        self.bind_label(normal_lbl);
        self.compile_stmts(&spec.not_on_overflow, flow, ln);
        self.bind_label(join_lbl);
    }

    /// Compiles an `UNSTRING ... INTO ...` statement.
    ///
    /// # Arguments
    ///
    /// * `spec` - `UNSTRING` specification.
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_unstring_stmt(
        &mut self,
        spec: &HirUnstringSpec,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
        let ln = self.span_line(spec.span, fallback_line);
        let overflow_lbl = self.new_label();
        let normal_lbl = self.new_label();
        let join_lbl = self.new_label();
        self.insns.push(DebugInsn::ExecStmt {
            stmt: Box::new(FlattenedStmt::UnstringSplit {
                spec: Box::new(spec.clone()),
                overflow_label: overflow_lbl,
                not_overflow_label: normal_lbl,
            }),
            line: ln,
        });
        self.bind_label(overflow_lbl);
        self.compile_stmts(&spec.on_overflow, flow, ln);
        self.emit_jump(join_lbl, ln);
        self.bind_label(normal_lbl);
        self.compile_stmts(&spec.not_on_overflow, flow, ln);
        self.bind_label(join_lbl);
    }

    /// Compiles an M20 (`JSON GENERATE`, `JSON PARSE`, `XML`, OO) statement.
    ///
    /// # Arguments
    ///
    /// * `m20` - Source [`HirM20Stmt`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    fn compile_m20_stmt(&mut self, m20: &HirM20Stmt, flow: FlowTargets, fallback_line: LineNumber) {
        if let HirM20Stmt::JsonGenerate(jg_spec) = m20 {
            let ln = self.span_line(jg_spec.span, fallback_line);
            let exc_lbl = self.new_label();
            let ok_lbl = self.new_label();
            let join_lbl = self.new_label();
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::JsonGen {
                    spec: jg_spec.clone(),
                    exc_label: exc_lbl,
                    not_exc_label: ok_lbl,
                }),
                line: ln,
            });
            self.bind_label(exc_lbl);
            self.compile_stmts(&jg_spec.on_exception, flow, ln);
            self.emit_jump(join_lbl, ln);
            self.bind_label(ok_lbl);
            self.compile_stmts(&jg_spec.not_on_exception, flow, ln);
            self.bind_label(join_lbl);
        } else {
            let ln = self.span_line(m20.span(), fallback_line);
            self.insns.push(DebugInsn::ExecStmt {
                stmt: Box::new(FlattenedStmt::NoopStmt),
                line: ln,
            });
        }
    }
}

/// Compiles `prog` into `(Vec<DebugInsn>, label_pcs, ProcedureDirectory)`.
///
/// # Arguments
///
/// * `prog` - Source [`HirProgram`].
/// * `source_map` - [`SourceMap`] resolving spans.
/// * `interner` - [`SymbolInterner`] resolving paragraph names.
/// * `prog_line` - Fallback 1-based line number of `PROGRAM-ID`.
fn compile_program_bytecode(
    prog: &HirProgram,
    source_map: &SourceMap,
    interner: &SymbolInterner,
    prog_line: LineNumber,
) -> (Vec<DebugInsn>, Vec<usize>, ProcedureDirectory) {
    let mut b = BytecodeBuilder {
        source_map,
        interner,
        insns: Vec::new(),
        label_pcs: Vec::new(),
    };
    b.compile_stmts(&prog.entry_statements, FlowTargets::default(), prog_line);

    let mut ret_labels = BTreeMap::new();
    let mut ordered_ret_labels = Vec::with_capacity(prog.procedures.len());
    for para in &prog.procedures {
        let lbl = b.new_label();
        ret_labels.insert(para.id, lbl);
        ordered_ret_labels.push(lbl);
    }

    let mut proc_dir = BTreeMap::new();
    let mut last_line = prog_line;
    for (para, &para_ret_lbl) in prog.procedures.iter().zip(&ordered_ret_labels) {
        if prog.fallthrough_limit_pid == Some(para.id) {
            b.insns.push(DebugInsn::HaltProgram { line: last_line });
        }
        let para_line = b.span_line(para.span, last_line);
        last_line = para_line;
        let cname = b
            .interner
            .resolve_canonical(para.name)
            .unwrap_or("PARA")
            .to_owned();
        let entry_pc = b.insns.len();
        proc_dir.insert(para.id, (entry_pc, cname.clone(), para_line));
        b.insns.push(DebugInsn::ParagraphEntry {
            proc_id: para.id,
            name_sym: para.name,
            name_text: cname,
            line: para_line,
        });
        let sec_ret_lbl = ret_labels.get(&para.section_end).copied();
        let para_flow = FlowTargets {
            para_return: Some(para_ret_lbl),
            sec_return: sec_ret_lbl,
            ..FlowTargets::default()
        };
        b.compile_stmts(&para.statements, para_flow, para_line);

        b.bind_label(para_ret_lbl);
        b.insns.push(DebugInsn::ParagraphReturnCheck {
            proc_id: para.id,
            line: para_line,
        });
    }
    b.insns.push(DebugInsn::HaltProgram { line: last_line });
    (b.insns, b.label_pcs, proc_dir)
}

/// Fast-forwards `state` at session creation past leading [`DebugInsn::ParagraphEntry`] headers
/// onto the first executable [`DebugInsn::ExecStmt`] (or [`DebugInsn::HaltProgram`] if empty).
///
/// # Arguments
///
/// * `insns` - Compiled instruction vector.
/// * `state` - Initial [`VmState`] at step `0`.
fn advance_to_initial_pausable_pc(insns: &[DebugInsn], state: &mut VmState) {
    loop {
        match insns.get(state.pc) {
            Some(DebugInsn::ParagraphEntry {
                proc_id, name_text, ..
            }) => {
                state.current_proc_id = Some(*proc_id);
                state.current_paragraph = Some(name_text.clone());
                state.pc += 1;
            }
            Some(DebugInsn::ParagraphReturnCheck { .. }) => {
                state.pc += 1;
            }
            Some(DebugInsn::HaltProgram { .. }) => {
                state.halted = true;
                break;
            }
            _ => break,
        }
    }
}

/// Precomputes tree nesting depth (`0` for root `01`/`77` items) for each entry in `slabs.fields`.
///
/// # Arguments
///
/// * `slabs` - Built [`ProgramSlabPlan`].
fn compute_field_depths(slabs: &ProgramSlabPlan) -> Vec<usize> {
    slabs
        .fields
        .iter()
        .map(|f| {
            let mut depth = 0_usize;
            let mut cur_parent = f.parent;
            while let Some(pid) = cur_parent {
                depth += 1;
                cur_parent = slabs.field(pid).and_then(|p| p.parent);
            }
            depth
        })
        .collect()
}

/// Maps [`HirRounding`] to [`coblang_decimal::RoundingMode`].
///
/// # Arguments
///
/// * `rnd` - HIR rounding mode.
const fn map_hir_rounding(rnd: HirRounding) -> RoundingMode {
    match rnd {
        HirRounding::Truncate => RoundingMode::Truncation,
        HirRounding::NearestAwayFromZero => RoundingMode::NearestAwayFromZero,
        HirRounding::NearestEven => RoundingMode::NearestEven,
        HirRounding::NearestTowardZero => RoundingMode::NearestTowardZero,
        HirRounding::Prohibited => RoundingMode::Prohibited,
        HirRounding::TowardGreater => RoundingMode::TowardGreater,
        HirRounding::TowardLesser => RoundingMode::TowardLesser,
        HirRounding::AwayFromZero => RoundingMode::AwayFromZero,
    }
}

/// Maps [`HirInspectQualifier`] to [`coblang_pic::InspectMatchKind`].
///
/// # Arguments
///
/// * `qual` - HIR `INSPECT` match qualifier.
const fn map_inspect_qual(qual: HirInspectQualifier) -> InspectMatchKind {
    match qual {
        HirInspectQualifier::Characters => InspectMatchKind::Characters,
        HirInspectQualifier::All => InspectMatchKind::All,
        HirInspectQualifier::Leading => InspectMatchKind::Leading,
        HirInspectQualifier::First => InspectMatchKind::First,
        HirInspectQualifier::Trailing => InspectMatchKind::Trailing,
    }
}

/// Extracts the declared decimal scale of `place.effective_ty`.
///
/// # Arguments
///
/// * `place` - Target [`HirPlace`].
const fn extract_place_scale(place: &HirPlace) -> i16 {
    match place.effective_ty {
        HirType::ZonedDecimal { scale, .. }
        | HirType::PackedDecimal { scale, .. }
        | HirType::BinaryInt { scale, .. }
        | HirType::NumericEdited { scale, .. } => scale.get(),
        _ => 0,
    }
}

/// Truncates `val` to `i64`.
///
/// # Arguments
///
/// * `val` - Source [`FixedDecimal`].
fn decimal_to_i64(val: &FixedDecimal) -> i64 {
    let (int_d, _) = val.rescale_scale_factor(ScaleFactor::ZERO, RoundingMode::Truncation);
    int_d
        .mantissa()
        .to_i128()
        .and_then(|v| i64::try_from(v).ok())
        .unwrap_or(0)
}

/// Truncates `val` to `i32` (for `RETURN-CODE`).
///
/// # Arguments
///
/// * `val` - Source [`FixedDecimal`].
fn decimal_to_i32(val: &FixedDecimal) -> i32 {
    i32::try_from(decimal_to_i64(val).clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(0)
}

/// Returns `true` when `expr` denotes a numeric value in relational comparisons.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
fn expr_is_numeric_valued(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Place(pl) => matches!(
            pl.effective_ty.category(),
            DataCategory::Numeric | DataCategory::Index
        ),
        HirExpr::LengthOf(_)
        | HirExpr::AddressOf(_)
        | HirExpr::Neg(_)
        | HirExpr::CallFunction { .. }
        | HirExpr::M12Call(_) => true,
        HirExpr::Const { value, .. } => matches!(
            value,
            HirConstValue::Decimal { .. }
                | HirConstValue::Float(_)
                | HirConstValue::Figurative(HirFigurative::Zero)
        ),
        HirExpr::Binary { op, .. } => *op != HirBinOp::Concat,
        HirExpr::M20(_) => false,
    }
}

/// Compares two ASCII/SBCS byte slices with COBOL trailing-space padding.
///
/// # Arguments
///
/// * `lhs` - Left character slice.
/// * `rhs` - Right character slice.
fn compare_space_padded(lhs: &[u8], rhs: &[u8]) -> Ordering {
    let max_len = lhs.len().max(rhs.len());
    for idx in 0..max_len {
        let lb = lhs.get(idx).copied().unwrap_or(b' ');
        let rb = rhs.get(idx).copied().unwrap_or(b' ');
        match lb.cmp(&rb) {
            Ordering::Equal => {}
            non_eq => return non_eq,
        }
    }
    Ordering::Equal
}

/// Compares two table element rows across ordered [`coblang_hir::HirSortTableKey`] specifications.
///
/// # Arguments
///
/// * `row_a` - First element byte slice.
/// * `row_b` - Second element byte slice.
/// * `keys` - Ordered sort keys.
/// * `overpunch` - Active [`OverpunchDialect`].
fn compare_table_rows(
    row_a: &[u8],
    row_b: &[u8],
    keys: &[coblang_hir::HirSortTableKey],
    overpunch: OverpunchDialect,
) -> Ordering {
    for key in keys {
        let start = key.rel_offset as usize;
        let end = start.saturating_add(key.byte_len as usize);
        let sa = row_a.get(start..end).unwrap_or(&[]);
        let sb = row_b.get(start..end).unwrap_or(&[]);
        let ord = if key.ty.category() == DataCategory::Numeric {
            let mut desc = MoveFieldDesc::standard_gnu(key.ty.clone());
            desc.overpunch = overpunch;
            let da = decode_numeric_field(sa, &desc).unwrap_or(FixedDecimal::ZERO);
            let db = decode_numeric_field(sb, &desc).unwrap_or(FixedDecimal::ZERO);
            da.cmp_numeric(&db)
        } else {
            compare_space_padded(sa, sb)
        };
        let directed = match key.direction {
            HirSortDirection::Ascending => ord,
            HirSortDirection::Descending => ord.reverse(),
        };
        if directed != Ordering::Equal {
            return directed;
        }
    }
    Ordering::Equal
}

/// Formats up to `max_bytes` of `raw` as space-separated uppercase hex (`"F0 F1 F2"`).
///
/// # Arguments
///
/// * `raw` - Raw storage bytes.
/// * `max_bytes` - Maximum byte prefix to format.
fn format_spaced_hex(raw: &[u8], max_bytes: usize) -> String {
    let slice = raw.get(..raw.len().min(max_bytes)).unwrap_or(raw);
    let mut out = String::with_capacity(slice.len() * 3 + 4);
    for (idx, &b) in slice.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let _ignored = write!(out, "{b:02X}");
    }
    if raw.len() > max_bytes {
        out.push_str(" ...");
    }
    out
}
