//! Cohesive `bytecode_compiler` submodule for `hir_debugger`.

use super::watch_and_verbs::{
    advance_to_initial_pausable_pc, compile_program_bytecode, compute_field_depths, decimal_to_i32,
    decimal_to_i64, map_hir_rounding,
};
use super::{
    Breakpoint, CHECKPOINT_INTERVAL_STEPS, CobolExecutionReport, DEFAULT_MAX_DEBUG_STEPS,
    DebugAction, DebugInsn, DebugStopReason, DebuggerSnapshot, FlattenedStmt, HirDebugSession,
    PerformStackFrame, RuntimePerformFrame, VmState,
};
use crate::ir_showcase::{
    LineCorrelation, ProgramSlabPlan, ShowcaseAsmTarget, SlabSectionKind, compile_hir_showcase,
    encode_const_into_slice, select_primary_program,
};
use crate::playground_sdk::{
    FrontendCompileOptions, LoweredFrontendUnit, coblang_wasm_lower_hir_with_options,
};
use coblang_common::{CoblangError, LineNumber, PointerByteWidth, Result};
use coblang_decimal::{HighOrderPolicy, PackedSignPolicy};
use coblang_hir::{DataCategory, HirExpr, HirPlace, HirRounding, HirSignConvention};
use coblang_pic::{MoveFieldDesc, MoveSource, execute_move};
use core::ops::Range;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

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
    pub(super) fn run_continue(&mut self) -> Result<DebuggerSnapshot> {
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
    pub(super) fn run_step_into(&mut self) -> Result<DebuggerSnapshot> {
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
    pub(super) fn run_step_over(&mut self) -> Result<DebuggerSnapshot> {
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
    pub(super) fn run_step_out(&mut self) -> Result<DebuggerSnapshot> {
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
    pub(super) fn run_step_back(&mut self) -> Result<DebuggerSnapshot> {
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
    pub(super) fn replay_forward_to_user_step(&mut self, target_user_steps: u64) -> Result<()> {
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
    pub(super) fn label_pc(&self, label_id: usize) -> usize {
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
    pub(super) fn pausable_stmt_line(&self, pc: usize) -> Option<LineNumber> {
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
    pub(super) fn is_pausable_pc(&self, pc: usize) -> bool {
        self.pausable_stmt_line(pc).is_some()
    }

    /// Returns the 1-based COBOL source line of the current instruction.
    pub(super) fn current_line(&self) -> Option<LineNumber> {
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
    pub(super) fn step_one_vm_insn(
        &mut self,
        honor_para_bp: bool,
    ) -> Result<Option<DebugStopReason>> {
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
    pub(super) fn advance_past_non_pausable_headers(&mut self) {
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
    pub(super) fn execute_flattened_stmt(&mut self, stmt: &FlattenedStmt) {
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
    pub(super) fn execute_control_flow_stmt(&mut self, stmt: &FlattenedStmt) {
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

    /// Borrows the read-only byte slice of `slab`.
    ///
    /// # Arguments
    ///
    /// * `slab` - Target [`SlabSectionKind`].
    pub(super) fn slab_bytes(&self, slab: SlabSectionKind) -> &[u8] {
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
    pub(super) fn slab_bytes_mut(&mut self, slab: SlabSectionKind) -> &mut [u8] {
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
    pub(super) fn with_slab_range_mut<R>(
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
    pub(super) fn resolve_place(
        &self,
        place: &HirPlace,
    ) -> (SlabSectionKind, Range<usize>, MoveFieldDesc) {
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
    pub(super) fn exec_move(&mut self, src: &HirExpr, dst: &HirPlace) {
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
    pub(super) fn exec_assign_arith(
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
}
