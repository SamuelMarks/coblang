//! Cohesive `watch_and_verbs` submodule for `hir_debugger`.

use super::{
    BytecodeBuilder, DebugInsn, FlattenedStmt, FlowTargets, HirDebugSession, ProcedureDirectory,
    VmState, WatchVariable,
};
use crate::ir_showcase::ProgramSlabPlan;
use coblang_common::{LineNumber, ScaleFactor, SourceSpan, SymbolId};
use coblang_decimal::{FixedDecimal, OverpunchDialect, RoundingMode};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    DataCategory, HirAdvancing, HirBinOp, HirCondition, HirConstValue, HirDisplayDevice,
    HirDivideRemainderSpec, HirExpr, HirFigurative, HirFlowExitKind, HirInspectQualifier,
    HirLoopKind, HirLoopTest, HirM12Arg, HirM20Stmt, HirPlace, HirProgram, HirRelOp, HirRounding,
    HirSortDirection, HirStmt, HirStringSpec, HirTruthValue, HirType, HirUnstringSpec,
};
use coblang_pic::{
    InspectMatchKind, MoveFieldDesc, check_field_is_numeric, decode_numeric_field,
    format_field_for_display,
};
use coblang_rt_core::field_ops::RelCmpOp;
use core::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Enclosing statement span, control-flow jump targets, and fallback line number.
#[derive(Clone, Copy)]
pub(super) struct StmtCompileLoc {
    /// Statement [`SourceSpan`].
    pub(super) span: SourceSpan,
    /// Enclosing control-flow targets.
    pub(super) flow: FlowTargets,
    /// Enclosing 1-based line number.
    pub(super) fallback_line: LineNumber,
}

impl StmtCompileLoc {
    /// Packs statement span, control-flow targets, and fallback line number.
    ///
    /// # Arguments
    ///
    /// * `span` - Statement [`SourceSpan`].
    /// * `flow` - Enclosing control-flow targets.
    /// * `fallback_line` - Enclosing 1-based line number.
    #[must_use]
    pub(super) const fn new(
        span: SourceSpan,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) -> Self {
        Self {
            span,
            flow,
            fallback_line,
        }
    }
}

impl HirDebugSession {
    /// Evaluates one [`HirM12Arg`] into byte representation when scalar/place.
    ///
    /// # Arguments
    ///
    /// * `arg` - M12 intrinsic argument.
    pub(super) fn eval_m12_arg_bytes(&self, arg: &HirM12Arg) -> Option<Vec<u8>> {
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
    pub(super) fn first_m12_bytes(&self, args: &[HirM12Arg]) -> Vec<u8> {
        args.first()
            .and_then(|a| self.eval_m12_arg_bytes(a))
            .unwrap_or_default()
    }

    /// Evaluates a canonical boolean [`HirCondition`].
    ///
    /// # Arguments
    ///
    /// * `cond` - Desugared [`HirCondition`].
    pub(super) fn eval_condition(&self, cond: &HirCondition) -> bool {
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
    pub(super) fn eval_class_check(&self, expr: &HirExpr, class_sym: SymbolId) -> bool {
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
    pub(super) fn eval_compare(&self, op: HirRelOp, lhs: &HirExpr, rhs: &HirExpr) -> bool {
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
    pub(super) fn eval_compare_alpha_bytes(&self, expr: &HirExpr) -> Vec<u8> {
        self.eval_raw_or_display_bytes(expr)
    }

    /// Formats all user Data Division items into hierarchical [`WatchVariable`] snapshots.
    pub(super) fn collect_watch_variables(&self) -> Vec<WatchVariable> {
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

impl BytecodeBuilder<'_> {
    /// Allocates a fresh jump label ID initialized to PC `0`.
    pub(super) fn new_label(&mut self) -> usize {
        let id = self.label_pcs.len();
        self.label_pcs.push(0);
        id
    }

    /// Binds `label_id` to the current instruction cursor (`self.insns.len()`).
    ///
    /// # Arguments
    ///
    /// * `label_id` - Label allocated by [`Self::new_label`].
    pub(super) fn bind_label(&mut self, label_id: usize) {
        let pc = self.insns.len();
        let _updated: Option<()> = self.label_pcs.get_mut(label_id).map(|slot| *slot = pc);
    }

    /// Emits an unconditional [`DebugInsn::InternalJump`] to `target_label`.
    ///
    /// # Arguments
    ///
    /// * `target_label` - Destination label ID.
    /// * `line` - Enclosing 1-based source line.
    pub(super) fn emit_jump(&mut self, target_label: usize, line: LineNumber) {
        self.insns
            .push(DebugInsn::InternalJump { target_label, line });
    }

    /// Resolves a [`SourceSpan`] to its 1-based [`LineNumber`], falling back to `fallback`.
    ///
    /// # Arguments
    ///
    /// * `span` - HIR [`SourceSpan`].
    /// * `fallback` - Enclosing [`LineNumber`].
    pub(super) fn span_line(&self, span: SourceSpan, fallback: LineNumber) -> LineNumber {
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
    pub(super) fn compile_stmts(
        &mut self,
        stmts: &[HirStmt],
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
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
    pub(super) fn compile_single_stmt(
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
                StmtCompileLoc::new(*span, flow, fallback_line),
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
                StmtCompileLoc::new(*span, flow, fallback_line),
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
    pub(super) fn compile_sentence_stmt(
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
    pub(super) fn compile_display_stmt(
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
    pub(super) fn compile_flow_exit_stmt(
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
    pub(super) fn compile_jump_or_misc_stmt(&mut self, stmt: &HirStmt, fallback_line: LineNumber) {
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
    /// * `loc` - Enclosing statement span, jump targets, and fallback line.
    pub(super) fn compile_assign_arith_stmt(
        &mut self,
        targets: &[(HirPlace, HirRounding)],
        expr: &HirExpr,
        on_size_error: &[HirStmt],
        not_on_size_error: &[HirStmt],
        loc: StmtCompileLoc,
    ) {
        let ln = self.span_line(loc.span, loc.fallback_line);
        let flow = loc.flow;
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
    pub(super) fn compile_divide_rem_stmt(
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
    pub(super) fn compile_if_stmt(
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
    /// * `loc` - Enclosing statement span, jump targets, and fallback line.
    pub(super) fn compile_loop_stmt(
        &mut self,
        kind: HirLoopKind,
        test_before: HirLoopTest,
        until: &HirCondition,
        body: &[HirStmt],
        cycle_step: &[HirStmt],
        loc: StmtCompileLoc,
    ) {
        let ln = self.span_line(loc.span, loc.fallback_line);
        let flow = loc.flow;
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
    pub(super) fn compile_string_verb_stmt(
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
    pub(super) fn compile_unstring_stmt(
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
    pub(super) fn compile_m20_stmt(
        &mut self,
        m20: &HirM20Stmt,
        flow: FlowTargets,
        fallback_line: LineNumber,
    ) {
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
pub(super) fn compile_program_bytecode(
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
pub(super) fn advance_to_initial_pausable_pc(insns: &[DebugInsn], state: &mut VmState) {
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
pub(super) fn compute_field_depths(slabs: &ProgramSlabPlan) -> Vec<usize> {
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
pub(super) const fn map_hir_rounding(rnd: HirRounding) -> RoundingMode {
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
pub(super) const fn map_inspect_qual(qual: HirInspectQualifier) -> InspectMatchKind {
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
pub(super) const fn extract_place_scale(place: &HirPlace) -> i16 {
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
pub(super) fn decimal_to_i64(val: &FixedDecimal) -> i64 {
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
pub(super) fn decimal_to_i32(val: &FixedDecimal) -> i32 {
    i32::try_from(decimal_to_i64(val).clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(0)
}

/// Returns `true` when `expr` denotes a numeric value in relational comparisons.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
pub(super) fn expr_is_numeric_valued(expr: &HirExpr) -> bool {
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
pub(super) fn compare_space_padded(lhs: &[u8], rhs: &[u8]) -> Ordering {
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
pub(super) fn compare_table_rows(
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
pub(super) fn format_spaced_hex(raw: &[u8], max_bytes: usize) -> String {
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
