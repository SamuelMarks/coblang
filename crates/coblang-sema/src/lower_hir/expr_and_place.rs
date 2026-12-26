//! Cohesive `expr_and_place` submodule for `lower_hir`.

use super::arith_and_move_stmts::{
    lower_call_stmt, lower_compute_stmt, lower_display_stmt, lower_goback_stmt,
    lower_goto_entry_stmt, lower_goto_stmt, lower_if_stmt, lower_perform_inline,
    lower_pure_high_partition_d, lower_set_stmt, lower_sort_table_or_file_fallback,
    lower_stop_stmt,
};
use super::control_and_call_stmts::{
    lower_add_stmt, lower_divide_stmt, lower_initialize_stmt, lower_multiply_stmt,
    lower_subtract_stmt,
};
use super::{
    AddParts, DivideParts, MultiplyParts, StmtExceptionCheckPolicy, SubtractParts, UnitLowerCtx,
    lower_expr_with_cat, lower_move_stmt, lower_perform_out_of_line,
};
use crate::m8_flow::{emit_flow_exit, lower_alter_stmt, lower_evaluate_stmt};
use coblang_common::{SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{HirFlowExitKind, HirReturnMode, HirStmt};
use coblang_syntax::ast::{DataRef, EventHandlers, ExitKind, Stmt};

impl UnitLowerCtx<'_> {
    /// Looks up a pre-interned builtin [`SymbolId`] by static canonical key.
    ///
    /// # Arguments
    ///
    /// * `name` - Static canonical symbol key.
    #[must_use]
    pub(crate) fn builtins_get(&self, name: &'static str) -> SymbolId {
        self.builtins.get(name)
    }

    /// Interns `"<unit_orig_name>; <active_proc_label>"` for `EXCEPTION-LOCATION` formatting.
    pub(crate) fn current_location_prefix_sym(&mut self) -> SymbolId {
        let prefix = format!("{}; {}", self.unit_orig_name, self.active_proc_label);
        self.interner.intern(&prefix).unwrap_or(self.builtins.zero)
    }

    /// Emits any pending `unit_turns` with `byte_offset <= limit_offset` into `out`.
    ///
    /// # Arguments
    ///
    /// * `limit_offset` - Inclusive source byte offset.
    /// * `out` - Output [`HirStmt`] vector.
    pub(crate) fn flush_turns_up_to(&mut self, limit_offset: u32, out: &mut Vec<HirStmt>) {
        while let Some((off, stmt)) = self.unit_turns.get(self.turn_cursor) {
            if *off <= limit_offset {
                out.push(HirStmt::SetTurn(stmt.clone()));
                self.turn_cursor += 1;
            } else {
                break;
            }
        }
    }

    /// Re-synchronizes lexical `>>TURN` state at paragraph/section entry when multiple `>>TURN`
    /// directives exist in the unit (so out-of-order `PERFORM` paragraphs observe lexical `>>TURN` state).
    ///
    /// # Arguments
    ///
    /// * `entry_offset` - Paragraph/section header byte offset.
    /// * `out` - Output [`HirStmt`] vector.
    pub(crate) fn emit_lexical_turn_sync(&mut self, entry_offset: u32, out: &mut Vec<HirStmt>) {
        self.flush_turns_up_to(entry_offset, out);
        if self.unit_turns.len() <= 1 {
            return;
        }
        for (off, turn_stmt) in &self.unit_turns {
            if *off <= entry_offset {
                out.push(HirStmt::SetTurn(turn_stmt.clone()));
            } else {
                break;
            }
        }
    }
}

/// Exhaustively lowers and typechecks a single AST [`Stmt`], appending desugared [`HirStmt`]s to `out`.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_one_stmt(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    let stmt_sp = stmt.span();
    ctx.flush_turns_up_to(stmt_sp.start.as_u32(), out);
    crate::typecheck::validate_stmt_constant_mutations(
        stmt,
        ctx.layout,
        ctx.scope,
        ctx.symtab,
        ctx.interner,
        ctx.sink,
    );
    lower_arith_or_move_partition(stmt, out, ctx);
    lower_flow_or_display_partition(stmt, out, ctx);
    lower_checked_high_partition_a(stmt, out, ctx);
    lower_checked_high_partition_b(stmt, out, ctx);
    lower_pure_high_partition(stmt, out, ctx);
    if ctx.stmt_ec_policy == StmtExceptionCheckPolicy::EmitChecks
        && let Some(verb_key) = stmt_ec_check_verb_key(stmt)
    {
        let location_sym = ctx.current_location_prefix_sym();
        let statement_sym = ctx.builtins_get(verb_key);
        out.push(HirStmt::CheckException(
            coblang_hir::HirCheckExceptionStmt {
                location_sym,
                statement_sym,
                span: stmt_sp,
            },
        ));
    }
}

/// Returns the canonical verb key when `stmt` is an elementary action capable of raising a runtime `EC-*`.
///
/// # Arguments
///
/// * `stmt` - AST [`Stmt`].
#[must_use]
pub(super) const fn stmt_ec_check_verb_key(stmt: &Stmt) -> Option<&'static str> {
    match stmt {
        Stmt::Move { .. } => Some("MOVE"),
        Stmt::Compute { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("COMPUTE")
        }
        Stmt::Add { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("ADD")
        }
        Stmt::Subtract { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("SUBTRACT")
        }
        Stmt::Multiply { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("MULTIPLY")
        }
        Stmt::Divide { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("DIVIDE")
        }
        Stmt::Display { .. } => Some("DISPLAY"),
        Stmt::Accept { .. } => Some("ACCEPT"),
        Stmt::Call { handlers, .. }
            if handlers.on_event.is_empty() && handlers.not_on_event.is_empty() =>
        {
            Some("CALL")
        }
        Stmt::StringVerb { handlers, .. }
            if handlers.on_event.is_empty() && handlers.not_on_event.is_empty() =>
        {
            Some("STRING")
        }
        Stmt::Unstring { handlers, .. }
            if handlers.on_event.is_empty() && handlers.not_on_event.is_empty() =>
        {
            Some("UNSTRING")
        }
        Stmt::Inspect { .. } => Some("INSPECT"),
        Stmt::Invoke { .. } => Some("INVOKE"),
        Stmt::Set { .. } => Some("SET"),
        Stmt::Allocate { .. } => Some("ALLOCATE"),
        Stmt::Free { .. } => Some("FREE"),
        Stmt::Commit { .. } => Some("COMMIT"),
        Stmt::Rollback { .. } => Some("ROLLBACK"),
        Stmt::Cobol2023(spec) => match &**spec {
            coblang_syntax::ast::Cobol2023StmtAst::AsyncCall(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("CALL")
            }
            coblang_syntax::ast::Cobol2023StmtAst::AsyncWait(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("WAIT")
            }
            coblang_syntax::ast::Cobol2023StmtAst::McsSend(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("SEND")
            }
            coblang_syntax::ast::Cobol2023StmtAst::McsReceive(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("RECEIVE")
            }
            _ => None,
        },
        _ => None,
    }
}

/// Lowers arithmetic (`ADD`, `SUBTRACT`, `MULTIPLY`, `DIVIDE`, `COMPUTE`), `MOVE`, and `SET` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_arith_or_move_partition(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Add {
            mode,
            operands,
            to_giving_mid,
            to_targets,
            giving_targets,
            size_error,
            span,
        } => lower_add_stmt(
            &AddParts {
                mode: *mode,
                operands,
                to_giving_mid: to_giving_mid.as_ref(),
                to_targets,
                giving_targets,
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Subtract {
            mode,
            subtrahends,
            from_giving_minuend,
            from_targets,
            giving_targets,
            size_error,
            span,
        } => lower_subtract_stmt(
            &SubtractParts {
                mode: *mode,
                subtrahends,
                from_giving_minuend: from_giving_minuend.as_ref(),
                from_targets,
                giving_targets,
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Multiply {
            lhs,
            rhs,
            by_targets,
            giving_targets,
            size_error,
            span,
        } => lower_multiply_stmt(
            &MultiplyParts {
                lhs,
                rhs: rhs.as_ref(),
                by_targets,
                giving_targets,
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Divide {
            orientation,
            lhs,
            rhs,
            into_targets,
            giving_targets,
            remainder,
            size_error,
            span,
        } => lower_divide_stmt(
            &DivideParts {
                orientation: *orientation,
                lhs,
                rhs: rhs.as_ref(),
                into_targets,
                giving_targets,
                remainder: remainder.as_ref(),
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Compute {
            targets,
            expr,
            size_error,
            span,
        } => lower_compute_stmt(targets, expr, size_error, *span, out, ctx),
        Stmt::Move {
            mode,
            source,
            targets,
            span,
        } => lower_move_stmt(*mode, source, targets, *span, out, ctx),
        Stmt::Set { actions, span } => lower_set_stmt(actions, *span, out, ctx),
        _ => {}
    }
}

/// Lowers `DISPLAY`, `IF`, `PERFORM`, `GO TO`, `CALL`, `GOBACK`, and `STOP` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_flow_or_display_partition(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Display {
            operands,
            upon,
            advancing,
            screen_ext,
            handlers,
            span,
        } => {
            let p_ctx = ctx.pic_ctx;
            let s_cat = ctx.screen_catalog;
            if !crate::m19_screen::try_lower_m19_display_stmt(
                &crate::m19_screen::ScreenDisplayLowerReq {
                    operands,
                    upon: *upon,
                    advancing: *advancing,
                    screen_ext: screen_ext.as_deref(),
                    handlers,
                    span: *span,
                },
                p_ctx,
                s_cat,
                out,
                ctx,
            ) {
                lower_display_stmt(operands, *upon, *advancing, handlers, *span, out, ctx);
            }
        }
        Stmt::If {
            condition,
            then_body,
            else_body,
            span,
        } => lower_if_stmt(condition, then_body, else_body, *span, out, ctx),
        Stmt::PerformOutofLine {
            start,
            thru,
            control,
            span,
        } => lower_perform_out_of_line(start, thru.as_ref(), control, *span, out, ctx),
        Stmt::PerformInline {
            control,
            body,
            span,
        } => lower_perform_inline(control, body, *span, out, ctx),
        Stmt::GoTo {
            targets,
            depending_on,
            span,
        } => lower_goto_stmt(targets, depending_on.as_ref(), *span, out, ctx),
        Stmt::GoToEntry {
            targets,
            depending_on,
            span,
        } => lower_goto_entry_stmt(targets, depending_on.as_ref(), *span, out, ctx),
        Stmt::Continue {
            after_seconds: None,
            span,
        } => crate::m13_exceptions::emit_continue_trace_hook_if_needed(*span, out, ctx),
        Stmt::Call {
            callee,
            args,
            returning,
            handlers,
            span,
        } => lower_call_stmt((callee, args, returning), handlers, *span, out, ctx),
        Stmt::Goback { returning, span } => lower_goback_stmt(returning.as_ref(), *span, out, ctx),
        Stmt::Stop { kind, span } => lower_stop_stmt(kind, *span, out, ctx),
        _ => {}
    }
}

/// Lowers reference-validated high-level verbs (`ACCEPT` through `INSPECT`).
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_checked_high_partition_a(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Accept {
            target,
            source,
            screen_ext,
            handlers,
            span,
        } => {
            lower_checked_accept_stmt(
                target,
                source,
                screen_ext.as_deref(),
                handlers,
                *span,
                out,
                ctx,
            );
        }
        Stmt::AcceptOmitted(spec) => {
            let p_ctx = ctx.pic_ctx;
            crate::m19_screen::lower_m19_accept_omitted(spec, p_ctx, out, ctx);
        }
        Stmt::Allocate {
            target,
            unit,
            initialized,
            returning,
            span,
        } => {
            crate::m11_pointers::lower_allocate_stmt(
                target,
                *unit,
                initialized,
                returning.as_ref(),
                *span,
                out,
                ctx,
            );
        }
        Stmt::Alter { pairs, span } => {
            lower_alter_stmt(pairs, *span, out, ctx);
        }
        Stmt::Cancel { targets, span } => {
            crate::m11_pointers::lower_cancel_stmt(targets, *span, out, ctx);
        }
        Stmt::Evaluate {
            subjects,
            branches,
            when_other,
            span,
        } => {
            lower_evaluate_stmt(subjects, branches, when_other, *span, out, ctx);
        }
        Stmt::Exhibit {
            named,
            changed,
            operands,
            upon,
            span,
        } => {
            crate::m09a_verbs::lower_exhibit_stmt(
                &crate::m09a_verbs::ExhibitStmtSpec {
                    named: *named,
                    changed: *changed,
                    operands,
                    upon: *upon,
                    span: *span,
                },
                out,
                ctx,
            );
        }
        Stmt::Free { targets, span } => {
            crate::m11_pointers::lower_free_stmt(targets, *span, out, ctx);
        }
        Stmt::Initialize {
            targets,
            filler,
            value_mode,
            replacing,
            span,
        } => {
            lower_initialize_stmt(targets, *filler, *value_mode, replacing, *span, out, ctx);
        }
        Stmt::Inspect {
            target,
            operations,
            span,
        } => {
            crate::m10_strings::lower_inspect_stmt(target, operations, *span, out, ctx);
        }
        _ => {}
    }
}

/// Dispatches a validated `ACCEPT` statement between Milestone M19 screen TUI `ACCEPT` and standard stream/environment `ACCEPT`.
///
/// # Arguments
///
/// * `target` - `ACCEPT` target data or screen reference.
/// * `source` - `ACCEPT` source classification.
/// * `screen_ext` - Optional extended screen `ACCEPT` clauses.
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_checked_accept_stmt(
    target: &DataRef,
    source: &coblang_syntax::ast::AcceptSource,
    screen_ext: Option<&coblang_syntax::ast::ScreenAcceptStmtAst>,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let p_ctx = ctx.pic_ctx;
    let s_cat = ctx.screen_catalog;
    if !crate::m19_screen::try_lower_m19_accept_stmt(
        &crate::m19_screen::ScreenAcceptLowerReq {
            target,
            source,
            screen_ext,
            handlers,
            span,
        },
        p_ctx,
        s_cat,
        out,
        ctx,
    ) {
        crate::m10_strings::lower_accept_stmt(target, source, handlers, span, out, ctx);
    }
}

/// Lowers reference-validated I/O, search, and string high-level verbs (`READ` through `WRITE`).
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_checked_high_partition_b(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Read {
            file,
            direction,
            into,
            key,
            lock_mode,
            retry,
            handlers,
            span,
        } => crate::m14_fileio::lower_read_stmt(
            &crate::m14_fileio::ReadStmtParts {
                file: *file,
                direction: *direction,
                into: into.as_ref(),
                key: key.as_ref(),
                lock_mode: *lock_mode,
                retry: Some(retry),
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Rewrite {
            record,
            target_mode,
            from,
            lock_mode,
            retry,
            handlers,
            span,
        } => crate::m14_fileio::lower_rewrite_stmt(
            &crate::m14_fileio::RewriteStmtParts {
                record,
                target_mode: *target_mode,
                from: from.as_ref(),
                lock_mode: *lock_mode,
                retry: Some(retry),
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Search {
            mode,
            table,
            varying,
            at_end,
            when_arms,
            span,
        } => crate::m9_tables::lower_search_stmt(
            &crate::m9_tables::SearchStmtParts {
                mode: *mode,
                table,
                varying: varying.as_ref(),
                at_end,
                when_arms,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::StringVerb {
            groups,
            into,
            pointer,
            handlers,
            span,
        } => {
            crate::m10_strings::lower_string_stmt(
                groups,
                into,
                pointer.as_ref(),
                handlers,
                *span,
                out,
                ctx,
            );
        }
        _ => lower_checked_high_partition_c(stmt, out, ctx),
    }
}

/// Lowers `UNSTRING`, `VALIDATE`, and `WRITE` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_checked_high_partition_c(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Unstring {
            source,
            delimiters,
            targets,
            pointer,
            tallying,
            handlers,
            span,
        } => {
            crate::m10_strings::lower_unstring_stmt(
                &crate::m10_strings::UnstringStmtParts {
                    source,
                    delimiters,
                    targets,
                    pointer: pointer.as_ref(),
                    tallying: tallying.as_ref(),
                    handlers,
                    span: *span,
                },
                out,
                ctx,
            );
        }
        Stmt::Validate { targets, span } => {
            crate::m09a_verbs::lower_validate_stmt(targets, *span, out, ctx);
        }
        Stmt::Cobol2023(spec) => {
            crate::cobol2023::lower_cobol2023_stmt(spec, out, ctx);
        }
        Stmt::Write {
            record,
            target_mode,
            from,
            advancing,
            handler_kind,
            handlers,
            span,
        } => crate::m14_fileio::lower_write_stmt(
            &crate::m14_fileio::WriteStmtParts {
                record,
                target_mode: *target_mode,
                from: from.as_ref(),
                advancing: advancing.as_ref(),
                handler_kind: *handler_kind,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        _ => {}
    }
}

/// Lowers pure tag-stamped M8–M20 high-level verbs (`CLOSE` through `XML-PARSE`).
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_pure_high_partition(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Close {
            files,
            dispositions,
            span,
        } => crate::m14_fileio::lower_close_stmt(files, dispositions, *span, out, ctx),
        Stmt::Comm(spec) => crate::comm_sema::lower_comm_stmt(spec, out, ctx),
        Stmt::Commit { span } => crate::m09a_verbs::lower_tx_control_stmt(
            crate::m09a_verbs::TxControlKind::Commit,
            *span,
            out,
            ctx,
        ),
        Stmt::Continue {
            after_seconds: Some(sec_expr),
            span,
        } => crate::m09a_verbs::lower_continue_after_stmt(sec_expr, *span, out, ctx),
        Stmt::Delete {
            files,
            kind,
            handlers,
            span,
        } => crate::m14_fileio::lower_delete_stmt(files, *kind, handlers, *span, out, ctx),
        Stmt::Enter { span, .. } => {
            crate::m13_exceptions::emit_continue_trace_hook_if_needed(*span, out, ctx);
        }
        Stmt::Entry {
            entry_name,
            using_params,
            span,
        } => crate::m09a_verbs::lower_entry_stmt(*entry_name, using_params, *span, out, ctx),
        Stmt::Exit { kind, span } => lower_exit_stmt(kind, *span, out, ctx),
        Stmt::Generate { target, span } => {
            let r_cat = ctx.report_catalog;
            crate::m18_report::lower_generate_stmt(*target, *span, r_cat, out, ctx);
        }
        Stmt::Initiate { reports, span } => {
            let r_cat = ctx.report_catalog;
            crate::m18_report::lower_initiate_stmt(reports, *span, r_cat, out, ctx);
        }
        Stmt::Invoke {
            receiver,
            method,
            args,
            returning,
            span,
        } => crate::m20_xml_json_oo::lower_invoke_stmt(
            receiver,
            method,
            args,
            returning.as_ref(),
            *span,
            out,
            ctx,
        ),
        Stmt::JsonGenerate {
            destination,
            source,
            count_in,
            name_mappings,
            suppress_clauses,
            converting_clauses,
            handlers,
            span,
        } => crate::m20_xml_json_oo::lower_json_generate_stmt(
            &crate::m20_xml_json_oo::JsonGenParts {
                destination,
                source,
                count_in: count_in.as_ref(),
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        _ => lower_pure_high_partition_b(stmt, out, ctx),
    }
}

/// Lowers `EXIT` variants (`EXIT PROGRAM`, `EXIT FUNCTION`, `EXIT METHOD`, `EXIT PARAGRAPH/SECTION/PERFORM`).
///
/// # Arguments
///
/// * `kind` - Parsed [`ExitKind`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_exit_stmt(
    kind: &ExitKind,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match kind {
        ExitKind::PlainEndpoint => {}
        ExitKind::Program(ret_opt) => {
            if ret_opt.is_some() && ctx.dialect.disabled_registers.contains("RETURN-CODE") {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(span),
                    String::from("RETURNING/GIVING not allowed for non-returning runtime elements"),
                ));
            }
            out.push(HirStmt::Return {
                mode: HirReturnMode::ExitProgram,
                code: ret_opt.as_ref().map(|r| lower_expr_with_cat(r, ctx).0),
                span,
            });
        }
        ExitKind::Function | ExitKind::Method => out.push(HirStmt::Return {
            mode: HirReturnMode::Goback,
            code: None,
            span,
        }),
        ExitKind::Paragraph => emit_flow_exit(HirFlowExitKind::ExitParagraph, span, out),
        ExitKind::Section => emit_flow_exit(HirFlowExitKind::ExitSection, span, out),
        ExitKind::PerformBreak => emit_flow_exit(HirFlowExitKind::ExitPerformBreak, span, out),
        ExitKind::PerformCycle => emit_flow_exit(HirFlowExitKind::ExitPerformCycle, span, out),
    }
}

/// Lowers `JSON-PARSE` through `SORT-TABLE` high-level verbs.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_pure_high_partition_b(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::JsonParse {
            source,
            destination,
            detail,
            name_mappings,
            suppress_clauses,
            converting_clauses,
            handlers,
            span,
        } => crate::m20_xml_json_oo::lower_json_parse_stmt(
            &crate::m20_xml_json_oo::JsonParseParts {
                source,
                destination,
                detail: *detail,
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Merge {
            sd_file,
            keys,
            collating_sequence,
            using_files,
            giving_files,
            output_proc,
            span,
        } => crate::m14_fileio::lower_merge_file_stmt(
            &crate::m14_fileio::MergeFileParts {
                sd_file: *sd_file,
                keys,
                collating_sequence: *collating_sequence,
                using_files,
                giving_files,
                output_proc: output_proc.as_ref(),
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::NextSentence { span } => emit_flow_exit(HirFlowExitKind::NextSentence, *span, out),
        Stmt::Open {
            entries,
            options,
            retries,
            span,
        } => crate::m14_fileio::lower_open_stmt(entries, options, retries, *span, out, ctx),
        Stmt::Raise { target, span } => {
            crate::m13_exceptions::lower_raise_stmt(target.as_ref(), *span, out, ctx);
        }
        Stmt::Release { record, from, span } => {
            crate::m14_fileio::lower_release_stmt(record, from.as_ref(), *span, out, ctx);
        }
        Stmt::Resume { target, span } => {
            crate::m13_exceptions::lower_resume_stmt(
                target.as_ref(),
                ctx.decl_region,
                ctx.normal_proc_cnt,
                *span,
                out,
                ctx,
            );
        }
        Stmt::Return {
            sd_file,
            into,
            handlers,
            header_end_span,
            span,
        } => {
            crate::m14_fileio::lower_return_stmt(
                *sd_file,
                into.as_ref(),
                handlers,
                *header_end_span,
                *span,
                out,
                ctx,
            );
        }
        Stmt::Rollback { span } => crate::m09a_verbs::lower_tx_control_stmt(
            crate::m09a_verbs::TxControlKind::Rollback,
            *span,
            out,
            ctx,
        ),
        Stmt::Seek { file, span } => {
            crate::m14_fileio::lower_seek_stmt(*file, *span, ctx);
        }
        _ => lower_pure_high_partition_c(stmt, out, ctx),
    }
}

/// Lowers `SORT` through `UNLOCK` high-level verbs.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_pure_high_partition_c(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::SortFile {
            sd_file,
            keys,
            duplicates_in_order,
            collating_sequence,
            using_files,
            input_proc,
            giving_files,
            output_proc,
            span,
        } => crate::m14_fileio::lower_sort_file_stmt(
            &crate::m14_fileio::SortFileParts {
                sd_file: *sd_file,
                keys,
                duplicates_in_order: *duplicates_in_order,
                collating_sequence: *collating_sequence,
                using_files,
                input_proc: input_proc.as_ref(),
                giving_files,
                output_proc: output_proc.as_ref(),
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::SortTable {
            table,
            keys,
            duplicates_in_order,
            collating_sequence,
            span,
        } => lower_sort_table_or_file_fallback(
            table,
            keys,
            *duplicates_in_order,
            *collating_sequence,
            *span,
            out,
            ctx,
        ),
        Stmt::Start {
            file,
            key_rel,
            position,
            key_length,
            handlers,
            span,
        } => crate::m14_fileio::lower_start_stmt(
            &crate::m14_fileio::StartStmtParts {
                file: *file,
                key_rel: key_rel.as_ref(),
                position: *position,
                key_length: key_length.as_ref(),
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Suppress { span } => {
            crate::m18_report::lower_suppress_stmt(*span, out, ctx);
        }
        Stmt::Terminate { reports, span } => {
            let r_cat = ctx.report_catalog;
            crate::m18_report::lower_terminate_stmt(reports, *span, r_cat, out, ctx);
        }
        Stmt::Transform {
            target,
            from,
            to,
            span,
        } => crate::m10_strings::lower_transform_stmt(target, from, to, *span, out, ctx),
        Stmt::Unlock { file, span } => {
            crate::m14_fileio::lower_unlock_stmt(*file, *span, out, ctx);
        }
        _ => lower_pure_high_partition_d(stmt, out, ctx),
    }
}
