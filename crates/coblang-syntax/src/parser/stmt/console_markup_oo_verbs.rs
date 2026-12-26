//! Cohesive `console_markup_oo_verbs` submodule for `stmt`.

use super::{NotHandlerOrder, is_block_terminator_word, is_verb_starter};
use crate::ast::proc_div::{DataRef, DataRefModifier};
use crate::ast::proc_div::{
    EventHandlers, Expr, InspectQualifier, PassingMode, PerformControl, QualifiedName,
    RoundedTarget, SizeErrorHandlers, Stmt, StopKind, WriteHandlerKind,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};
use coblang_pp::MarginZone;

impl Parser<'_> {
    /// Parses `[ON] SIZE ERROR ... [NOT [ON] SIZE ERROR ...]` handlers.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - Explicit scope terminator (`"END-ADD"`, `"END-COMPUTE"`, etc.).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_size_error_handlers(&mut self, end_kw: &str) -> Result<SizeErrorHandlers> {
        let ev = self.parse_generic_event_handlers(&["SIZE"], end_kw)?;
        Ok(SizeErrorHandlers {
            on_size_error: ev.on_event,
            not_on_size_error: ev.not_on_event,
        })
    }

    /// Parses `[ON] <event_kw> ... [NOT [ON] <event_kw> ...]` (`EXCEPTION` or `OVERFLOW`).
    ///
    /// # Arguments
    ///
    /// * `event_kw` - `"EXCEPTION"` or `"OVERFLOW"`.
    /// * `end_kw` - Scope terminator keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_event_handlers(
        &mut self,
        event_kw: &str,
        end_kw: &str,
    ) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&[event_kw], end_kw)
    }

    /// Parses `CALL` `ON EXCEPTION` / `ON OVERFLOW` / `NOT ON EXCEPTION` handlers.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_call_handlers(&mut self) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&["EXCEPTION", "OVERFLOW"], "END-CALL")
    }

    /// Parses `READ` / `RETURN` `[AT] END` and `INVALID KEY` handlers.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - `"END-READ"` or `"END-RETURN"`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_read_or_return_handlers(&mut self, end_kw: &str) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&["END", "INVALID"], end_kw)
    }

    /// Parses `INVALID KEY` / `NOT INVALID KEY` handlers.
    ///
    /// # Arguments
    ///
    /// * `end_kw` - Scope terminator keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_invalid_key_or_exception_handlers(
        &mut self,
        end_kw: &str,
    ) -> Result<EventHandlers> {
        self.parse_generic_event_handlers(&["INVALID", "EXCEPTION"], end_kw)
    }

    /// Parses `WRITE` `[AT] END-OF-PAGE` / `EOP` / `INVALID KEY` handlers alongside their kind.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_write_handlers(&mut self) -> Result<(WriteHandlerKind, EventHandlers)> {
        let kind = if self.at_event_offset(0, &["END-OF-PAGE", "EOP"])
            || (self.at_word("NOT") && self.at_event_offset(1, &["END-OF-PAGE", "EOP"]))
        {
            WriteHandlerKind::EndOfPage
        } else if self.at_event_offset(0, &["INVALID"])
            || (self.at_word("NOT") && self.at_event_offset(1, &["INVALID"]))
        {
            WriteHandlerKind::InvalidKey
        } else {
            WriteHandlerKind::None
        };
        let handlers =
            self.parse_generic_event_handlers(&["END-OF-PAGE", "EOP", "INVALID"], "END-WRITE")?;
        Ok((kind, handlers))
    }

    /// Parses `[ON|AT] <event_kws> [ERROR|KEY] ...` and `NOT [ON|AT] <event_kws> [ERROR|KEY] ...`.
    ///
    /// # Arguments
    ///
    /// * `event_kws` - Event trigger keywords (e.g. `&["SIZE"]`, `&["END", "INVALID"]`).
    /// * `end_kw` - Enclosing verb scope terminator.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_generic_event_handlers(
        &mut self,
        event_kws: &[&str],
        end_kw: &str,
    ) -> Result<EventHandlers> {
        let mut h = EventHandlers::default();
        let mut stop_for_not: Vec<&str> = event_kws.to_vec();
        stop_for_not.extend_from_slice(&["AT", "ON", end_kw]);
        let mut order = NotHandlerOrder::NoneYet;
        loop {
            if self.at_word("NOT") && self.at_event_offset(1, event_kws) {
                let not_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("NOT conditional exception handler", not_sp);
                let _ignored = self.consume_any_word(&["ON", "AT"]);
                let _ignored = self.consume_any_word(event_kws);
                let _ignored = self.consume_any_word(&["ERROR", "KEY"]);
                if order == NotHandlerOrder::NoneYet {
                    order = NotHandlerOrder::NotSeenFirst;
                }
                h.not_on_event = self.parse_stmt_block(&stop_for_not)?;
            } else if self.at_event_offset(0, event_kws) {
                let _ignored = self.consume_any_word(&["ON", "AT"]);
                let _ignored = self.consume_any_word(event_kws);
                let _ignored = self.consume_any_word(&["ERROR", "KEY"]);
                h.on_event = self.parse_stmt_block(&[end_kw, "NOT"])?;
                if order == NotHandlerOrder::NotSeenFirst
                    && self.dialect.base_dialect == coblang_common::Dialect::Cobol85
                    && !self.is_explicitly_relaxed()
                {
                    let msg = if event_kws.contains(&"END-OF-PAGE") {
                        "NOT AT END-OF-PAGE before AT END-OF-PAGE does not conform to COBOL 85"
                    } else {
                        "NOT EXCEPTION before EXCEPTION does not conform to COBOL 85"
                    };
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                        Some(self.current_span()),
                        String::from(msg),
                    ));
                }
                order = NotHandlerOrder::OnSeen;
            } else {
                break;
            }
        }
        Ok(h)
    }

    /// Checks whether token `offset` starts `[ON|AT] <event_kws>`.
    ///
    /// # Arguments
    ///
    /// * `offset` - Token lookahead offset (`0` for positive, `1` after `NOT`).
    /// * `event_kws` - Permitted event keywords.
    #[must_use]
    pub(crate) fn at_event_offset(&self, offset: usize, event_kws: &[&str]) -> bool {
        let Some(first) = self.peek_word_str_at(offset) else {
            return false;
        };
        event_kws.contains(&first)
            || (matches!(first, "ON" | "AT")
                && self
                    .peek_word_str_at(offset + 1)
                    .is_some_and(|second| event_kws.contains(&second)))
    }

    /// Returns `true` when positioned at `READY TRACE` or `RESET TRACE`.
    #[must_use]
    pub(crate) fn at_trace_stmt_start(&self) -> bool {
        matches!(self.current_word(), Some("READY" | "RESET")) && self.peek_word_at(1, "TRACE")
    }

    /// Returns the canonical uppercase keyword string and [`coblang_common::SymbolId`] of the next non-separator `Word` token.
    #[must_use]
    pub(super) fn current_word_and_sym(&self) -> Option<(&str, coblang_common::SymbolId)> {
        let tok = self
            .peek_non_sep_at(0)
            .unwrap_or(&super::super::SENTINEL_EOF);
        match tok.kind {
            TokenKind::Word { sym, .. } => Some((self.kw_str(sym), sym)),
            _ => None,
        }
    }

    /// Returns `true` when `(w, sym)` starts a statement verb in the active dialect (excluding `SEND` when declared as data or in COBOL 2014+).
    ///
    /// # Arguments
    ///
    /// * `w` - Candidate uppercase word.
    /// * `sym` - Underlying [`coblang_common::SymbolId`] of the candidate token.
    #[must_use]
    pub(super) fn is_active_verb_starter(&self, w: &str, sym: coblang_common::SymbolId) -> bool {
        if self.defined_macro_verbs.contains_key(&sym) {
            return true;
        }
        if self.word_directives.unreserved_syms.contains(&sym) {
            return false;
        }
        if self.declared_data_names.contains(&sym) && !self.dialect.is_reserved_word(w) {
            return false;
        }
        if matches!(w, "DEFINE" | "ENTER" | "SEEK") && self.dialect.is_reserved_word(w) {
            return true;
        }
        if self.dialect.is_strict_standard_cobol() && !self.dialect.is_reserved_word(w) {
            return false;
        }
        if w == "SEND" {
            if self.dialect.base_dialect == coblang_common::Dialect::Cobol2014 {
                return false;
            }
            if self.declared_data_names.contains(&sym) {
                return false;
            }
        }
        if w == "WAIT" && self.declared_data_names.contains(&sym) {
            return false;
        }
        is_verb_starter(Some(w))
    }

    /// Returns `true` when `w` is a block/branch terminator in the active dialect (`ELSE`, `WHEN`, `END-*`, or pre-COBOL-85 `OTHERWISE`).
    ///
    /// # Arguments
    ///
    /// * `w` - Uppercase keyword string.
    /// * `sym` - Underlying [`coblang_common::SymbolId`] of the candidate token.
    #[must_use]
    pub(super) fn is_active_block_terminator(
        &self,
        w: &str,
        sym: coblang_common::SymbolId,
    ) -> bool {
        if self.word_directives.unreserved_syms.contains(&sym) {
            return false;
        }
        if self.declared_data_names.contains(&sym) && !self.dialect.is_reserved_word(w) {
            return false;
        }
        is_block_terminator_word(w)
            || (self.dialect.base_dialect.is_pre_cobol85() && w == "OTHERWISE")
    }

    /// Returns `true` when at `.`, EOF, a contextual `stop_words` entry, a verb starter, or `END-*`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Contextual stop keywords.
    #[must_use]
    pub(crate) fn at_clause_boundary(&self, stop_words: &[&str]) -> bool {
        self.at_end_or_period()
            || ((self.dialect.format_variant
                == coblang_diag::dialect_conf::SourceFormatVariant::Cobol85
                || self.dialect.base_dialect.is_cobol85_or_earlier()
                || self.is_explicitly_relaxed())
                && self.at_sentence_boundary())
            || self.starts_compound_handler()
            || self.at_trace_stmt_start()
            || self.current_word_and_sym().is_some_and(|(w, sym)| {
                stop_words.contains(&w)
                    || self.is_active_verb_starter(w, sym)
                    || self.is_active_block_terminator(w, sym)
            })
    }

    /// Returns `true` when at `.`, EOF, `stop_words`, a non-call-arg verb starter, or `END-*`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Contextual stop keywords.
    #[must_use]
    pub(super) fn at_call_arg_boundary(&self, stop_words: &[&str]) -> bool {
        self.at_end_or_period()
            || self.starts_compound_handler()
            || self.at_trace_stmt_start()
            || self.current_word_and_sym().is_some_and(|(w, sym)| {
                stop_words.contains(&w)
                    || (is_verb_starter_excluding_call_arg(Some(w))
                        && self.is_active_verb_starter(w, sym))
                    || self.is_active_block_terminator(w, sym)
            })
    }

    /// Returns `true` when at EOF, `END DECLARATIVES`, a section header, or post-`PROCEDURE` boundary.
    #[must_use]
    pub(super) fn at_section_or_decl_end(&self) -> bool {
        self.at_eof()
            || self.starts_after_proc_division()
            || self.at_end_declaratives()
            || self.at_section_header()
    }

    /// Returns `true` when at EOF, `END DECLARATIVES`, a section, paragraph, or post-`PROCEDURE` boundary.
    #[must_use]
    pub(super) fn at_sentence_boundary(&self) -> bool {
        self.at_section_or_decl_end() || self.at_paragraph_header()
    }

    /// Scans ahead within the current arithmetic statement to check if `GIVING` precedes the next verb/period.
    #[must_use]
    pub(super) fn lookahead_has_giving_before_end(&self) -> bool {
        let mut idx = self.pos;
        let mut depth = 0_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Period => return false,
                TokenKind::Word { sym, .. } if depth == 0 => {
                    let w = self.sym_str(sym);
                    if w == "GIVING" {
                        return true;
                    }
                    if is_verb_starter(Some(w))
                        || is_block_terminator_word(w)
                        || matches!(w, "SIZE" | "REMAINDER")
                    {
                        return false;
                    }
                }
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Returns the leading section-name [`coblang_common::SymbolId`] when positioned at `<sec-name> SECTION [seg].`.
    #[must_use]
    pub(crate) fn section_header_sym(&self) -> Option<coblang_common::SymbolId> {
        let first = self
            .peek_non_sep_at(0)
            .unwrap_or(&super::super::SENTINEL_EOF);
        let sym = match first.kind {
            TokenKind::Word { sym, .. } => {
                if self.sym_str(sym) == "EXIT" {
                    return None;
                }
                sym
            }
            TokenKind::IntegerLit(sym) => sym,
            _ => return None,
        };
        if !self.peek_word_at(1, "SECTION") {
            return None;
        }
        let third = self
            .peek_non_sep_at(2)
            .unwrap_or(&super::super::SENTINEL_EOF);
        let has_dot = third.kind == TokenKind::Period
            || (matches!(third.kind, TokenKind::IntegerLit(_))
                && self
                    .peek_non_sep_at(3)
                    .is_some_and(|t| t.kind == TokenKind::Period))
            || (matches!(third.kind, TokenKind::Plus | TokenKind::Minus)
                && self
                    .peek_non_sep_at(3)
                    .is_some_and(|t| matches!(t.kind, TokenKind::IntegerLit(_)))
                && self
                    .peek_non_sep_at(4)
                    .is_some_and(|t| t.kind == TokenKind::Period));
        has_dot.then_some(sym)
    }

    /// Returns `true` when positioned at `<sec-name> SECTION [seg].`.
    #[must_use]
    pub(crate) fn at_section_header(&self) -> bool {
        self.section_header_sym().is_some()
    }

    /// Returns `true` when positioned at `<para-name>.` (Area A in fixed format, non-verb in free format).
    #[must_use]
    pub(crate) fn at_paragraph_header(&self) -> bool {
        let first = self
            .peek_non_sep_at(0)
            .unwrap_or(&super::super::SENTINEL_EOF);
        let second = self
            .peek_non_sep_at(1)
            .unwrap_or(&super::super::SENTINEL_EOF);
        if second.kind != TokenKind::Period {
            return false;
        }
        match first.kind {
            TokenKind::IntegerLit(_) => {
                let mut back = self.pos;
                while let Some(prev_idx) = back.checked_sub(1)
                    && self
                        .tokens
                        .get(prev_idx)
                        .is_some_and(|t| matches!(t.kind, TokenKind::Comma | TokenKind::Semicolon))
                {
                    back = prev_idx;
                }
                let Some(prev) = back.checked_sub(1).and_then(|i| self.tokens.get(i)) else {
                    return true;
                };
                if prev.kind == TokenKind::Period {
                    return true;
                }
                let first_line = self.line_no_for_span(first.span);
                let prev_line = self.line_no_for_span(prev.span);
                if first_line <= prev_line {
                    return false;
                }
                if first.span.expansion_id != coblang_common::ExpansionId::ROOT {
                    return false;
                }
                let idx = self
                    .root_line_map
                    .partition_point(|&(off, _)| off <= first.span.start.as_u32());
                let line_start = idx
                    .checked_sub(1)
                    .and_then(|i| self.root_line_map.get(i))
                    .map_or(0, |&(off, _)| off);
                first.span.start.as_u32().saturating_sub(line_start) < 11
            }
            TokenKind::Word { sym, area, .. } => {
                let w = self.sym_str(sym);
                if self.is_active_verb_starter(w, sym)
                    || self.is_active_block_terminator(w, sym)
                    || matches!(w, "END" | "SECTION")
                {
                    return false;
                }
                match area {
                    MarginZone::AreaA => true,
                    MarginZone::FreeFlow => self
                        .pos
                        .checked_sub(1)
                        .and_then(|i| self.tokens.get(i))
                        .is_none_or(|prev| {
                            prev.kind == TokenKind::Period
                                || self.line_no_for_span(first.span)
                                    > self.line_no_for_span(prev.span)
                        }),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Returns `true` when positioned at `END PROGRAM/FUNCTION/CLASS/INTERFACE/METHOD` or a nested program.
    #[must_use]
    pub(crate) fn starts_after_proc_division(&self) -> bool {
        self.starts_nested_program() || self.at_end_unit_header()
    }

    /// Skips tokens inside a malformed `UNSTRING` statement until `END-UNSTRING`, `.`, or the next verb.
    pub(super) fn skip_malformed_unstring_tail(&mut self) {
        while !self.at_end_or_period()
            && !self.at_word("END-UNSTRING")
            && !is_verb_starter(self.current_word())
        {
            self.advance();
        }
    }
}

/// Checks if `w` is a verb starter excluding `OMITTED` / `FUNCTION` inside `CALL ... USING`.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
pub(super) fn is_verb_starter_excluding_call_arg(w: Option<&str>) -> bool {
    is_verb_starter(w)
}

/// Flips `LEADING` <-> `TRAILING` when an `INSPECT` statement specifies `BACKWARD`.
///
/// # Arguments
///
/// * `qual` - Parsed [`InspectQualifier`].
/// * `scan_dir` - Scan direction (`Forward` vs `Backward`).
#[must_use]
pub(super) const fn orient_inspect_qualifier(
    qual: InspectQualifier,
    scan_dir: crate::parser::stmt_diag::InspectScanDir,
) -> InspectQualifier {
    match scan_dir {
        crate::parser::stmt_diag::InspectScanDir::Forward => qual,
        crate::parser::stmt_diag::InspectScanDir::Backward => match qual {
            InspectQualifier::Leading => InspectQualifier::Trailing,
            InspectQualifier::Trailing => InspectQualifier::Leading,
            other => other,
        },
    }
}

impl Parser<'_> {
    /// Returns `true` when ACUCOBOL `THREAD` statement syntax is active in the current dialect.
    #[must_use]
    pub(crate) fn is_acu_thread_enabled(&self) -> bool {
        if self.dialect.explicit_not_reserved_words.contains("THREAD") {
            return false;
        }
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Acu
                | coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
        ) || self.dialect.reserved_words.contains("THREAD")
            || self.dialect.explicit_reserved_words.contains("THREAD")
    }

    /// Validates a `HANDLE [IN] <ident>` target on `PERFORM THREAD` or `CALL IN THREAD`.
    ///
    /// # Arguments
    ///
    /// * `h_sym` - Interned handle variable symbol.
    /// * `h_sp` - Source span of the handle variable token.
    pub(super) fn check_thread_handle_target(
        &mut self,
        h_sym: coblang_common::SymbolId,
        h_sp: SourceSpan,
    ) {
        if let Some(subkind) = self.handle_items.get(&h_sym)
            && !matches!(
                subkind,
                crate::parser::HandleSubkind::Generic | crate::parser::HandleSubkind::Thread
            )
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(h_sp),
                String::from("HANDLE must be either a generic or a THREAD HANDLE"),
            ));
        }
    }

    /// Parses ACUCOBOL `PERFORM THREAD ... [HANDLE [IN] h] body END-PERFORM` or diagnoses strict unreserved `THREAD`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `PERFORM`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_perform_thread_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        if !self.is_acu_thread_enabled() {
            let (proc_start, thru) = self.parse_proc_range()?;
            if matches!(
                self.current_word(),
                Some("WITH" | "TEST" | "UNTIL" | "VARYING")
            ) {
                while !self.at_end_or_period()
                    && !self.at_word("HANDLE")
                    && !self.current_word_and_sym().is_some_and(|(w, sym)| {
                        self.is_active_verb_starter(w, sym) || is_block_terminator_word(w)
                    })
                {
                    self.advance();
                }
                if self.at_word("HANDLE") {
                    let h_sp = self.current_span();
                    self.advance();
                    let _ignored = self.consume_any_word(&["IN", "OF"]);
                    let _ignored = self.eat_word();
                    self.emit_syntax_error(h_sp, "'handle' is not defined");
                    self.emit_syntax_error(start, "invalid expression: unfinished expression");
                    return Ok(Stmt::Continue {
                        after_seconds: None,
                        span: start.merge(self.current_span()),
                    });
                }
            }
            let control = self.parse_perform_control()?;
            return Ok(Stmt::PerformOutofLine {
                start: proc_start,
                thru,
                control,
                span: start.merge(self.current_span()),
            });
        }

        self.advance();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("THREAD is not implemented"),
        ));
        if self.consume_word("HANDLE") {
            let _ignored = self.consume_any_word(&["IN", "OF"]);
            if let Some((h_sym, h_sp, _)) = self.eat_word() {
                self.check_thread_handle_target(h_sym, h_sp);
            }
        }
        let control = self.parse_perform_control()?;
        if self.consume_word("HANDLE") {
            let _ignored = self.consume_any_word(&["IN", "OF"]);
            if let Some((h_sym, h_sp, _)) = self.eat_word() {
                self.check_thread_handle_target(h_sym, h_sp);
            }
        }
        let body_sp = self.current_span();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(body_sp),
            String::from("THREAD is not implemented"),
        ));
        self.inline_perform_depth = self.inline_perform_depth.saturating_add(1);
        let body_res = self.parse_stmt_block(&["END-PERFORM"]);
        self.inline_perform_depth = self.inline_perform_depth.saturating_sub(1);
        let body = body_res?;
        let _ignored = self.consume_scope_terminator("END-PERFORM");
        Ok(Stmt::PerformInline {
            control,
            body,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses ACUCOBOL `STOP THREAD <handle>` or diagnoses strict unreserved `THREAD`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `STOP`.
    pub(super) fn parse_stop_thread_stmt(&mut self, start: SourceSpan) -> Stmt {
        if !self.is_acu_thread_enabled() {
            let th_sp = self.current_span();
            self.advance();
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0004UndefinedSymbol,
                Some(th_sp),
                String::from("'thread' is not defined, but is a reserved word in another dialect"),
            ));
            if !self.at_clause_boundary(&[]) {
                let next_sp = self.current_span();
                self.emit_syntax_error(next_sp, "syntax error, unexpected Identifier");
                self.advance();
            }
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        }
        self.advance();
        if let Some((h_sym, h_sp, _)) = self.eat_word() {
            self.check_thread_handle_target(h_sym, h_sp);
        }
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("STOP THREAD is replaced by STOP RUN"),
        ));
        Stmt::Stop {
            kind: StopKind::Run(None),
            span: start.merge(self.current_span()),
        }
    }

    /// Parses ACUCOBOL `CALL [IN] THREAD callee [HANDLE [IN] h] [USING ...] ... [END-CALL]` or diagnoses strict unreserved `THREAD`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `CALL`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_call_thread_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        if !self.is_acu_thread_enabled() {
            let _ignored = self.consume_word("IN");
            let th_sp = self.current_span();
            self.emit_syntax_error(
                th_sp,
                "syntax error, unexpected Identifier, expecting THREAD",
            );
            while !self.at_end_or_period() && !self.at_word("END-CALL") {
                self.advance();
            }
            if self.at_word("END-CALL") {
                self.emit_syntax_error(self.current_span(), "syntax error, unexpected END-CALL");
                self.advance();
            }
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        let _ignored = self.consume_word("IN");
        let _ignored = self.consume_word("THREAD");
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("THREAD is not implemented"),
        ));
        let callee = self.parse_expr()?;
        if self.consume_word("HANDLE") {
            let _ignored = self.consume_any_word(&["IN", "OF"]);
            if let Some((h_sym, h_sp, _)) = self.eat_word() {
                self.check_thread_handle_target(h_sym, h_sp);
            }
        }
        let post_sp = self.current_span();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(post_sp),
            String::from("THREAD is not implemented"),
        ));
        let mut args = Vec::new();
        if self.consume_word("USING") {
            let mut sticky_mode = PassingMode::ByReference;
            while !self.at_call_arg_boundary(&[
                "RETURNING",
                "GIVING",
                "ON",
                "EXCEPTION",
                "OVERFLOW",
                "NOT",
                "END-CALL",
            ]) {
                let arg = self.parse_single_call_arg(sticky_mode)?;
                if let crate::ast::proc_div::CallArg::Value { mode, .. } = &arg {
                    sticky_mode = *mode;
                }
                args.push(arg);
            }
        }
        let returning = if self.consume_any_word(&["RETURNING", "GIVING"]) {
            if self.consume_any_word(&["OMITTED", "NOTHING"]) {
                crate::ast::proc_div::CallReturning::Omitted
            } else {
                crate::ast::proc_div::CallReturning::Target(self.parse_data_ref()?)
            }
        } else {
            crate::ast::proc_div::CallReturning::Implicit
        };
        let handlers = self.parse_call_handlers()?;
        let _ignored = self.consume_scope_terminator("END-CALL");
        Ok(Stmt::Call {
            callee,
            args,
            returning,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Emits `HANDLE item not allowed here: '<name>'` for a misused ACUCOBOL handle variable.
    ///
    /// # Arguments
    ///
    /// * `h_sym` - Interned handle item symbol.
    /// * `span` - Error span.
    pub(super) fn emit_handle_not_allowed(
        &mut self,
        h_sym: coblang_common::SymbolId,
        span: SourceSpan,
    ) {
        let orig = self
            .interner
            .resolve_original(h_sym)
            .unwrap_or("handle")
            .to_owned();
        self.sink.emit(coblang_diag::Diagnostic::error(
            coblang_diag::DiagnosticCode::E0003Syntax,
            Some(span),
            format!("HANDLE item not allowed here: '{orig}'"),
        ));
    }

    /// Returns `Some(sym)` if `dref` directly references a declared ACUCOBOL `USAGE HANDLE` variable.
    ///
    /// # Arguments
    ///
    /// * `dref` - Inspected [`DataRef`].
    #[must_use]
    pub(super) fn handle_sym_in_dref(&self, dref: &DataRef) -> Option<coblang_common::SymbolId> {
        (dref.modifier == DataRefModifier::Plain && self.handle_items.contains_key(&dref.name.base))
            .then_some(dref.name.base)
    }

    /// Finds the first ACUCOBOL `USAGE HANDLE` reference inside `expr`, returning `(sym, span)`.
    ///
    /// # Arguments
    ///
    /// * `expr` - Inspected [`Expr`].
    #[must_use]
    pub(super) fn first_handle_in_expr(
        &self,
        expr: &Expr,
    ) -> Option<(coblang_common::SymbolId, SourceSpan)> {
        match expr {
            Expr::Data(dref) => self.handle_sym_in_dref(dref).map(|s| (s, dref.span)),
            Expr::Unary { operand, .. } => self.first_handle_in_expr(operand),
            Expr::Binary { lhs, rhs, .. } => self
                .first_handle_in_expr(lhs)
                .or_else(|| self.first_handle_in_expr(rhs)),
            _ => None,
        }
    }

    /// Finds the first ACUCOBOL `USAGE HANDLE` reference across `exprs`.
    ///
    /// # Arguments
    ///
    /// * `exprs` - Slice of [`Expr`]s.
    #[must_use]
    pub(super) fn first_handle_in_exprs(
        &self,
        exprs: &[Expr],
    ) -> Option<(coblang_common::SymbolId, SourceSpan)> {
        exprs.iter().find_map(|e| self.first_handle_in_expr(e))
    }

    /// Finds the first ACUCOBOL `USAGE HANDLE` reference across `targets`.
    ///
    /// # Arguments
    ///
    /// * `targets` - Slice of [`RoundedTarget`]s.
    #[must_use]
    pub(super) fn first_handle_in_rounded_targets(
        &self,
        targets: &[RoundedTarget],
    ) -> Option<(coblang_common::SymbolId, SourceSpan)> {
        targets.iter().find_map(|rt| {
            self.handle_sym_in_dref(&rt.target)
                .map(|s| (s, rt.target.span))
        })
    }

    /// Returns `true` when positioned at CODASYL `EQUALS` or `FROM` assignment operators inside `COMPUTE`.
    #[must_use]
    pub(super) fn at_compute_codasyl_assign_op(&self) -> bool {
        self.at_word("FROM")
            || (self.at_word("EQUALS")
                && self
                    .current_word_and_sym()
                    .is_some_and(|(_, sym)| !self.declared_data_names.contains(&sym)))
    }

    /// Returns `true` when the CODASYL `COBOL-60` `DEFINE` macro-verb keyword is active at statement start.
    #[must_use]
    pub(super) fn is_define_verb_enabled(&self) -> bool {
        self.dialect.base_dialect == coblang_common::Dialect::Cobol60
            || (self.dialect.is_strict_standard_cobol() && !self.at_declared_data_word())
    }

    /// Returns `true` when the CODASYL `ENTER language-name [routine-name]` verb is active.
    #[must_use]
    pub(super) fn is_enter_verb_enabled(&self) -> bool {
        self.dialect.is_reserved_word("ENTER")
            || (self.dialect.is_strict_standard_cobol() && !self.at_declared_data_word())
    }

    /// Returns `true` when the CODASYL `SEEK file-name [RECORD]` mass-storage verb is active (`COBOL-60`..=`COBOL-68`).
    #[must_use]
    pub(super) fn is_seek_verb_enabled(&self) -> bool {
        self.dialect.is_reserved_word("SEEK")
    }

    /// Returns `true` when the current token is a word matching a declared Data Division symbol.
    #[must_use]
    pub(super) fn at_declared_data_word(&self) -> bool {
        self.current_word_and_sym()
            .is_some_and(|(_, sym)| self.declared_data_names.contains(&sym))
    }

    /// Parses `ENTER language-name [routine-name]` (`COBOL-60`..=`COBOL-74`; obsolete in `COBOL-85`, deleted in `COBOL-2002+`).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `ENTER`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors.
    pub(super) fn parse_enter_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        if self.dialect.is_strict_standard_cobol()
            && !self.dialect.base_dialect.is_cobol85_or_earlier()
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "ENTER statement does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        } else if self.dialect.base_dialect == coblang_common::Dialect::Cobol85 {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0002Obsolete,
                coblang_diag::WarningGroup::Obsolete,
                Some(start),
                String::from("ENTER statement is obsolete in COBOL-85"),
            ));
        }
        let language = if let Some((lang_sym, _)) = self.eat_any_word_or_string_sym() {
            lang_sym
        } else {
            self.emit_syntax_error(self.current_span(), "expected language-name after `ENTER`");
            self.interner.intern("__MISSING_LANG")?
        };
        let routine = if self.at_clause_boundary(&[]) {
            None
        } else {
            self.eat_any_word_or_string_sym().map(|(s, _)| s)
        };
        Ok(Stmt::Enter {
            language,
            routine,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `SEEK file-name [RECORD]` (`COBOL-61`..=`COBOL-68`).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `SEEK`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors.
    pub(super) fn parse_seek_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let file = if let Some((f_sym, _, _)) = self.eat_word() {
            f_sym
        } else {
            self.emit_syntax_error(self.current_span(), "expected file-name after `SEEK`");
            self.interner.intern("__MISSING_SEEK")?
        };
        let _ignored = self.consume_word("RECORD");
        Ok(Stmt::Seek {
            file,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses a CODASYL `COBOL-60` `DEFINE verb-name ...` macro-verb declaration and registers it in `self.defined_macro_verbs`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `DEFINE`.
    pub(super) fn parse_define_macro_verb_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        if self.dialect.base_dialect != coblang_common::Dialect::Cobol60 {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "DEFINE statement does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
            while !self.at_end_or_period() {
                self.advance();
            }
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        }
        let Some((verb_sym, _, _)) = self.eat_word() else {
            self.emit_syntax_error(
                self.current_span(),
                "expected macro verb name after `DEFINE`",
            );
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        };
        let _ignored = self.consume_word("WITH");
        let is_format_form = self.consume_word("FORMAT");
        if is_format_form {
            let _ignored = self.consume_word("IS");
        }
        let mut format = Vec::new();
        let had_lparen = !is_format_form && self.peek().kind == TokenKind::LParen;
        if had_lparen {
            self.enter_paren();
        }
        while !self.at_end_or_period()
            && self.peek().kind != TokenKind::Eq
            && !matches!(self.current_word(), Some("AS" | "IS" | "PROCEDURE"))
        {
            if had_lparen && self.peek().kind == TokenKind::RParen {
                break;
            }
            if matches!(
                self.peek().kind,
                TokenKind::Comma | TokenKind::Semicolon | TokenKind::Star
            ) {
                self.advance();
                continue;
            }
            if let Some((item_sym, _, _)) = self.eat_word() {
                let canon = self.kw_str(item_sym);
                if is_format_form
                    && matches!(
                        canon,
                        "TO" | "FROM" | "BY" | "INTO" | "GIVING" | "WITH" | "ON"
                    )
                {
                    format.push(crate::parser::MacroFormatItem::NoiseWord(item_sym));
                } else {
                    format.push(crate::parser::MacroFormatItem::Param(item_sym));
                }
            } else {
                break;
            }
        }
        if had_lparen {
            let _ignored = self.exit_paren();
        }
        let body = if self.consume_word("PROCEDURE") {
            let _ignored = self.consume_word("IS");
            let proc_sym = self.eat_word().map_or(verb_sym, |(s, _, _)| s);
            crate::parser::MacroVerbBody::ProcedureTarget(proc_sym)
        } else {
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            } else {
                let _ignored = self.consume_any_word(&["AS", "IS"]);
            }
            let mut body_tokens = Vec::new();
            while !self.at_end_or_period() {
                body_tokens.push(self.peek().clone());
                self.advance();
            }
            body_tokens.push(crate::token::Token::new(
                TokenKind::Eof,
                self.current_span(),
            ));
            crate::parser::MacroVerbBody::InlineTokens(body_tokens)
        };
        self.defined_macro_verbs
            .insert(verb_sym, crate::parser::DefinedMacroVerb { format, body });
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Expands an invocation of a `COBOL-60` `DEFINE` macro-verb into standard [`Stmt`] AST nodes.
    ///
    /// # Arguments
    ///
    /// * `def` - Registered [`crate::parser::DefinedMacroVerb`] specification.
    /// * `start` - Invocation start span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn expand_defined_macro_verb_stmt(
        &mut self,
        def: &crate::parser::DefinedMacroVerb,
        start: SourceSpan,
    ) -> Result<Stmt> {
        self.enter_depth()?;
        let res = self.expand_defined_macro_verb_inner(def, start);
        self.exit_depth();
        res
    }

    /// Inner implementation of [`Self::expand_defined_macro_verb_stmt`] executed inside a depth guard.
    ///
    /// # Arguments
    ///
    /// * `def` - Registered [`crate::parser::DefinedMacroVerb`] specification.
    /// * `start` - Invocation start span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn expand_defined_macro_verb_inner(
        &mut self,
        def: &crate::parser::DefinedMacroVerb,
        start: SourceSpan,
    ) -> Result<Stmt> {
        self.advance();
        let call_parens = self.peek().kind == TokenKind::LParen;
        if call_parens {
            self.enter_paren();
        }
        let mut bindings: std::collections::BTreeMap<
            coblang_common::SymbolId,
            Vec<crate::token::Token>,
        > = std::collections::BTreeMap::new();
        for item in &def.format {
            match *item {
                crate::parser::MacroFormatItem::NoiseWord(nw) => {
                    if let TokenKind::Word { sym, .. } = self.peek().kind
                        && sym == nw
                    {
                        self.advance();
                    }
                }
                crate::parser::MacroFormatItem::Param(psym) => {
                    self.skip_separators();
                    let arg_toks = self.capture_macro_actual_arg_tokens();
                    bindings.insert(psym, arg_toks);
                    self.skip_separators();
                }
            }
        }
        if call_parens {
            let _ignored = self.exit_paren();
        }
        let full_span = start.merge(self.current_span());
        match &def.body {
            crate::parser::MacroVerbBody::ProcedureTarget(proc_sym) => Ok(Stmt::PerformOutofLine {
                start: QualifiedName {
                    base: *proc_sym,
                    qualifiers: Vec::new(),
                    span: full_span,
                },
                thru: None,
                control: PerformControl::Once,
                span: full_span,
            }),
            crate::parser::MacroVerbBody::InlineTokens(tpl_tokens) => {
                self.parse_substituted_macro_tokens(tpl_tokens, &bindings, full_span)
            }
        }
    }
}
