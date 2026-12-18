//! Parser routines for ISO-2023 `ASYNC`, `WAIT`, and MCS verbs.

use coblang_common::{Result, SourceSpan, StandardEra};
use coblang_diag::{Diagnostic, DiagnosticCode};

use crate::ast::{
    AsyncCallStmtAst, AsyncPerformStmtAst, AsyncPerformTargetAst, AsyncTargetAst, AsyncWaitStmtAst,
    Cobol2023StmtAst, EventHandlers, McsConvActionAst, McsReceiveStmtAst, McsSendStmtAst,
    McsWaitModeAst, Stmt,
};

use super::Parser;

/// Stop-words terminating clause operands inside ISO-2023 MCS `SEND` and `RECEIVE`.
const MCS_STOP_WORDS: &[&str] = &[
    "TO",
    "FROM",
    "INTO",
    "WITH",
    "NO",
    "WAIT",
    "CONVERSATION",
    "KEEPING",
    "ENDING",
    "ON",
    "NOT",
    "EXCEPTION",
    "END-SEND",
    "END-RECEIVE",
];

impl Parser<'_> {
    /// Emits `E0009DialectUnconformable` when `feature_label` is used in a strict standard profile prior to `COBOL-2023`.
    ///
    /// # Arguments
    ///
    /// * `feature_label` - Human-readable COBOL-2023 feature name.
    /// * `span` - Offending token span.
    pub(crate) fn check_cobol2023_feature(&mut self, feature_label: &str, span: SourceSpan) {
        if self.dialect.is_strict_standard_cobol()
            && self
                .dialect
                .base_dialect
                .standard_era()
                .is_some_and(|e| e < StandardEra::Cobol2023)
        {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!("{feature_label} does not conform to active dialect"),
            ));
        }
    }

    /// Consumes `ASYNC [[IS | IN] data-ref | DETACH]` when positioned at `ASYNC`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Surrounding clause stop words preventing runaway identifier consumption.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn try_parse_async_clause(
        &mut self,
        stop_words: &[&str],
    ) -> Result<Option<AsyncTargetAst>> {
        if !self.at_word("ASYNC") {
            return Ok(None);
        }
        let sp = self.current_span();
        self.advance();
        self.check_cobol2023_feature("ASYNC execution facility", sp);
        if self.consume_word("DETACH") {
            return Ok(Some(AsyncTargetAst::Detached));
        }
        let had_prep = self.consume_any_word(&["IN", "IS", "TO"]);
        if !had_prep && self.at_clause_boundary(stop_words) {
            return Ok(Some(AsyncTargetAst::Detached));
        }
        let handle = self.parse_data_ref()?;
        Ok(Some(AsyncTargetAst::Handle(handle)))
    }

    /// Parses `PERFORM ASYNC [IN handle | DETACH] <inline-stmts> END-PERFORM` or `PERFORM ASYNC IN h proc-1` after `PERFORM`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `PERFORM`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_leading_async_perform(&mut self, start: SourceSpan) -> Result<Stmt> {
        let target = self
            .try_parse_async_clause(&["END-PERFORM"])?
            .unwrap_or(AsyncTargetAst::Detached);
        self.inline_perform_depth = self.inline_perform_depth.saturating_add(1);
        let body_res = self.parse_stmt_block(&["END-PERFORM"]);
        self.inline_perform_depth = self.inline_perform_depth.saturating_sub(1);
        let body = body_res?;
        let _ignored = self.consume_scope_terminator("END-PERFORM");
        Ok(Stmt::Cobol2023(Box::new(Cobol2023StmtAst::AsyncPerform(
            AsyncPerformStmtAst {
                body: AsyncPerformTargetAst::Inline { body },
                target,
                span: start.merge(self.current_span()),
            },
        ))))
    }

    /// Wraps an out-of-line `PERFORM proc-1 [THRU proc-2] ASYNC [IN handle | DETACH]` into [`Stmt::Cobol2023`].
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `PERFORM`.
    /// * `proc_start` - Starting paragraph/section name.
    /// * `thru` - Optional `THRU` ending paragraph/section name.
    /// * `target` - Parsed [`AsyncTargetAst`].
    pub(crate) fn finish_out_of_line_async_perform(
        &mut self,
        start: SourceSpan,
        proc_start: crate::ast::QualifiedName,
        thru: Option<crate::ast::QualifiedName>,
        target: AsyncTargetAst,
    ) -> Stmt {
        if self.inline_perform_depth == 0 {
            let _ignored = self.consume_scope_terminator("END-PERFORM");
        }
        Stmt::Cobol2023(Box::new(Cobol2023StmtAst::AsyncPerform(
            AsyncPerformStmtAst {
                body: AsyncPerformTargetAst::OutOfLine {
                    start: proc_start,
                    thru,
                },
                target,
                span: start.merge(self.current_span()),
            },
        )))
    }

    /// Builds [`Stmt::Cobol2023`] (`AsyncCall`) from a parsed `CALL ... ASYNC` statement.
    ///
    /// # Arguments
    ///
    /// * `spec` - Populated [`AsyncCallStmtAst`].
    #[must_use]
    pub(crate) fn build_async_call_stmt(spec: AsyncCallStmtAst) -> Stmt {
        Stmt::Cobol2023(Box::new(Cobol2023StmtAst::AsyncCall(spec)))
    }

    /// Parses `WAIT [FOR] handle-1 [handle-2 ...] [COUNT [IN] cnt] [COMPLETED [INTO flag]] [ON EXCEPTION ...] [END-WAIT]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `WAIT`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_wait_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.check_cobol2023_feature("WAIT statement", start);
        let _ignored = self.consume_word("FOR");
        let mut handles = Vec::new();
        let mut count_into = None;
        let mut completed_into = None;
        let wait_stops = &["COUNT", "COMPLETED", "ON", "NOT", "EXCEPTION", "END-WAIT"];
        while !self.at_clause_boundary(wait_stops) {
            handles.push(self.parse_data_ref()?);
        }
        while !self.at_clause_boundary(&["ON", "NOT", "EXCEPTION", "END-WAIT"]) {
            if self.consume_word("COUNT") {
                let _ignored = self.consume_any_word(&["IN", "IS", "INTO"]);
                count_into = Some(self.parse_data_ref()?);
            } else if self.consume_word("COMPLETED") {
                let _ignored = self.consume_any_word(&["INTO", "IN", "IS"]);
                if !self.at_clause_boundary(&["COUNT", "ON", "NOT", "EXCEPTION", "END-WAIT"]) {
                    completed_into = Some(self.parse_data_ref()?);
                }
            } else {
                break;
            }
        }
        let wait_events = self.parse_mcs_or_wait_handlers("END-WAIT")?;
        let _ignored = self.consume_scope_terminator("END-WAIT");
        Ok(Stmt::Cobol2023(Box::new(Cobol2023StmtAst::AsyncWait(
            AsyncWaitStmtAst {
                handles,
                count_into,
                completed_into,
                handlers: wait_events,
                span: start.merge(self.current_span()),
            },
        ))))
    }

    /// Returns `true` when the token after `SEND` begins an ISO/IEC 1989:2023 MCS `SEND` statement
    /// rather than a legacy COBOL-68/74/85 `CD` `SEND cd-name ...`.
    #[must_use]
    pub(crate) fn starts_iso2023_mcs_send(&self) -> bool {
        matches!(
            self.peek_word_str_at(1),
            Some("TO" | "FROM" | "CONVERSATION")
        )
    }

    /// Returns `true` when the token after `RECEIVE` begins an ISO/IEC 1989:2023 MCS `RECEIVE` statement
    /// rather than a legacy COBOL-68/74/85 `CD` `RECEIVE cd-name ...`.
    #[must_use]
    pub(crate) fn starts_iso2023_mcs_receive(&self) -> bool {
        matches!(
            self.peek_word_str_at(1),
            Some("FROM" | "INTO" | "CONVERSATION")
        )
    }

    /// Parses ISO/IEC 1989:2023 MCS `SEND [TO dest] FROM src [WITH [NO] WAIT [sec]] [CONVERSATION [IN] h] [KEEPING | ENDING] ... [END-SEND]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `SEND`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_mcs_send_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.check_cobol2023_feature("MCS SEND statement", start);
        let mut destination = None;
        let mut source = None;
        let mut conversation = None;
        let mut conv_action = McsConvActionAst::None;
        let mut wait_mode = McsWaitModeAst::NoWait;
        while !self.at_clause_boundary(&["ON", "NOT", "EXCEPTION", "END-SEND"]) {
            if self.consume_word("TO") {
                destination = Some(self.parse_expr()?);
            } else if self.consume_word("FROM") {
                source = Some(self.parse_expr()?);
            } else if !self.try_parse_mcs_shared_clause(
                &mut conversation,
                &mut conv_action,
                &mut wait_mode,
            )? {
                break;
            }
        }
        let handlers = self.parse_mcs_or_wait_handlers("END-SEND")?;
        let _ignored = self.consume_scope_terminator("END-SEND");
        Ok(Stmt::Cobol2023(Box::new(Cobol2023StmtAst::McsSend(
            McsSendStmtAst {
                destination,
                source,
                conversation,
                conv_action,
                wait_mode,
                handlers,
                span: start.merge(self.current_span()),
            },
        ))))
    }

    /// Parses ISO/IEC 1989:2023 MCS `RECEIVE [FROM src] INTO dst [WITH [NO] WAIT [sec]] [CONVERSATION [IN] h] [KEEPING | ENDING] ... [END-RECEIVE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `RECEIVE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_mcs_receive_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.check_cobol2023_feature("MCS RECEIVE statement", start);
        let mut source = None;
        let mut destination = None;
        let mut conversation = None;
        let mut conv_action = McsConvActionAst::None;
        let mut wait_mode = McsWaitModeAst::NoWait;
        while !self.at_clause_boundary(&["ON", "NOT", "EXCEPTION", "END-RECEIVE"]) {
            if self.consume_word("FROM") {
                source = Some(self.parse_expr()?);
            } else if self.consume_word("INTO") {
                destination = Some(self.parse_data_ref()?);
            } else if !self.try_parse_mcs_shared_clause(
                &mut conversation,
                &mut conv_action,
                &mut wait_mode,
            )? {
                break;
            }
        }
        let handlers = self.parse_mcs_or_wait_handlers("END-RECEIVE")?;
        let _ignored = self.consume_scope_terminator("END-RECEIVE");
        Ok(Stmt::Cobol2023(Box::new(Cobol2023StmtAst::McsReceive(
            McsReceiveStmtAst {
                source,
                destination,
                conversation,
                conv_action,
                wait_mode,
                handlers,
                span: start.merge(self.current_span()),
            },
        ))))
    }

    /// Parses a shared `[CONVERSATION [IN] h]`, `[KEEPING | ENDING [CONVERSATION]]`, or `[WITH] [NO] WAIT [sec]` clause.
    ///
    /// # Arguments
    ///
    /// * `conversation` - Output conversation handle slot.
    /// * `conv_action` - Output `KEEPING` / `ENDING` disposition.
    /// * `wait_mode` - Output `WITH [NO] WAIT` policy.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn try_parse_mcs_shared_clause(
        &mut self,
        conversation: &mut Option<crate::ast::DataRef>,
        conv_action: &mut McsConvActionAst,
        wait_mode: &mut McsWaitModeAst,
    ) -> Result<bool> {
        if self.consume_word("CONVERSATION") {
            let _ignored = self.consume_any_word(&["IN", "IS"]);
            *conversation = Some(self.parse_data_ref()?);
            return Ok(true);
        }
        if self.consume_word("KEEPING") {
            let _ignored = self.consume_word("CONVERSATION");
            *conv_action = McsConvActionAst::Keeping;
            return Ok(true);
        }
        if self.consume_word("ENDING") {
            let _ignored = self.consume_word("CONVERSATION");
            *conv_action = McsConvActionAst::Ending;
            return Ok(true);
        }
        let had_with = self.consume_word("WITH");
        if self.consume_word("NO") {
            let _ignored = self.consume_word("WAIT");
            *wait_mode = McsWaitModeAst::NoWait;
            return Ok(true);
        }
        if self.consume_word("WAIT") {
            if self.at_clause_boundary(MCS_STOP_WORDS) {
                *wait_mode = McsWaitModeAst::WaitDefault;
            } else {
                *wait_mode = McsWaitModeAst::WaitSeconds(self.parse_expr()?);
            }
            return Ok(true);
        }
        Ok(had_with)
    }

    /// Parses optional `[ON] EXCEPTION ...` and `NOT [ON] EXCEPTION ...` handler blocks terminated by `end_kw`.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - Scope terminator keyword (`"END-WAIT"`, `"END-SEND"`, or `"END-RECEIVE"`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_mcs_or_wait_handlers(&mut self, end_kw: &str) -> Result<EventHandlers> {
        let mut handlers = EventHandlers::default();
        loop {
            if self.at_word("NOT") && matches!(self.peek_word_str_at(1), Some("ON" | "EXCEPTION")) {
                self.advance();
                let _ignored = self.consume_word("ON");
                let _ignored = self.consume_word("EXCEPTION");
                handlers.not_on_event = self.parse_stmt_block(&["ON", "EXCEPTION", end_kw])?;
            } else if self.at_word("EXCEPTION")
                || (self.at_word("ON") && self.peek_word_at(1, "EXCEPTION"))
            {
                let _ignored = self.consume_word("ON");
                let _ignored = self.consume_word("EXCEPTION");
                handlers.on_event =
                    self.parse_stmt_block(&["NOT", "END-WAIT", "END-SEND", "END-RECEIVE", end_kw])?;
            } else {
                break;
            }
        }
        Ok(handlers)
    }
}
