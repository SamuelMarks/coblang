//! Cohesive `extended_display_accept` submodule for `report_screen`.

use super::{DisplayParseAccum, ScreenClauseSite, ScreenCoordAxis, ScreenSyntaxPresence};
use crate::ast::proc_div::{
    AcceptSource, DataRef, DisplayAdvancing, EventHandlers, Expr, SetAction, Stmt,
};
use crate::ast::report_screen::{
    ScreenAcceptStmtAst, ScreenAcceptTargetAst, ScreenClauseAst, ScreenDisplayItemAst,
    ScreenDisplayStmtAst, SetScreenAttrToggleAst,
};
use crate::parser::Parser;
use crate::parser::data::{is_bare_usage_keyword, match_figurative_word};
use crate::token::TokenKind;
use coblang_common::{Dialect, Result, SourceSpan};

impl Parser<'_> {
    /// Scans ahead from `self.pos` (`TokenKind::LParen`) to check for a top-level `,` before `)`.
    #[must_use]
    pub(super) fn lparen_has_top_level_comma(&self) -> bool {
        let mut idx = self.pos.saturating_add(1);
        let mut depth = 1_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth = depth.saturating_add(1),
                TokenKind::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return false;
                    }
                }
                TokenKind::Comma if depth == 1 => return true,
                TokenKind::Period | TokenKind::Eof => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Parses `DISPLAY` supporting both stream I/O and extended M19 screen items/clauses.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening `DISPLAY` verb span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_display_stmt_m19(&mut self, start: SourceSpan) -> Result<Stmt> {
        if self.at_display_window_start() {
            return Ok(self.parse_display_window_stmt(start));
        }
        if self.at_display_message_start() {
            return Ok(self.parse_display_message_stmt(start));
        }
        let mut operands = Vec::new();
        let mut acc = DisplayParseAccum {
            items: Vec::new(),
            upon: None,
            trailing_upon: None,
            advancing: DisplayAdvancing::AdvanceLine,
            no_advancing_span: None,
            screen_syntax: ScreenSyntaxPresence::NoneSeen,
        };
        let mut leading_clauses: Vec<ScreenClauseAst> = Vec::new();

        while !self.at_clause_boundary(&["END-DISPLAY"])
            && !self.at_event_offset(
                0,
                &[
                    "EXCEPTION",
                    "INVALID",
                    "OVERFLOW",
                    "END",
                    "EOP",
                    "END-OF-PAGE",
                ],
            )
        {
            self.tick()?;
            if self.try_parse_display_upon_or_advancing(&mut acc) {
                continue;
            }
            if let Some(ms_pos) = self.try_parse_ms_position_clause()? {
                acc.screen_syntax = ScreenSyntaxPresence::Seen;
                leading_clauses.push(ms_pos);
                continue;
            }
            let cl_sp = self.current_span();
            if let Some(sc) =
                self.try_parse_common_screen_attr_clause(cl_sp, ScreenClauseSite::AcceptOrDisplay)?
            {
                acc.screen_syntax = ScreenSyntaxPresence::Seen;
                if let Some(last) = acc.items.last_mut() {
                    last.clauses.push(sc);
                } else {
                    leading_clauses.push(sc);
                }
                continue;
            }
            let item_sp = self.current_span();
            let expr = self.parse_display_operand_expr()?;
            operands.push(expr.clone());
            let mut item_clauses = std::mem::take(&mut leading_clauses);
            self.parse_display_item_trailing_clauses(
                &mut item_clauses,
                &mut leading_clauses,
                &mut acc.screen_syntax,
            )?;
            acc.items.push(ScreenDisplayItemAst {
                operand: Some(expr),
                clauses: item_clauses,
                upon: None,
                span: item_sp,
            });
        }

        if !leading_clauses.is_empty() {
            let sp = leading_clauses.first().map_or(start, ScreenClauseAst::span);
            acc.items.push(ScreenDisplayItemAst {
                operand: None,
                clauses: leading_clauses,
                upon: None,
                span: sp,
            });
        }

        let handlers = self.parse_generic_event_handlers(&["EXCEPTION"], "END-DISPLAY")?;
        Ok(self.finish_display_stmt_m19(start, operands, acc, handlers))
    }

    /// Consumes optional `END-DISPLAY`, emits terminator diagnostics if absent, and builds [`Stmt::Display`].
    ///
    /// # Arguments
    ///
    /// * `start` - Opening `DISPLAY` verb span.
    /// * `operands` - Flat stream `DISPLAY` operand expressions.
    /// * `acc` - Accumulated screen/stream display items and clauses.
    /// * `handlers` - Parsed `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub(super) fn finish_display_stmt_m19(
        &mut self,
        start: SourceSpan,
        operands: Vec<Expr>,
        acc: DisplayParseAccum,
        handlers: EventHandlers,
    ) -> Stmt {
        let end_span = self.current_span();
        if !self.consume_word("END-DISPLAY") {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Terminator,
                Some(start),
                String::from("DISPLAY statement not terminated by END-DISPLAY"),
            ));
        }
        let stmt_span = start.merge(end_span);
        let screen_ext = if acc.screen_syntax == ScreenSyntaxPresence::Seen
            || acc.advancing == DisplayAdvancing::NoAdvancing
            || acc.items.len() > 1
            || acc.upon.is_some()
        {
            Some(Box::new(ScreenDisplayStmtAst {
                items: acc.items,
                trailing_upon: acc.trailing_upon,
                advancing: acc.advancing,
                no_advancing_span: acc.no_advancing_span,
                handlers: handlers.clone(),
                span: stmt_span,
            }))
        } else {
            None
        };
        Stmt::Display {
            operands,
            upon: acc.upon,
            advancing: acc.advancing,
            screen_ext,
            handlers,
            span: stmt_span,
        }
    }

    /// Checks whether the cursor sits at `DISPLAY [FLOATING|STANDARD|INITIAL|INDEPENDENT] WINDOW` or `DISPLAY SUBWINDOW`.
    #[must_use]
    pub(super) fn at_display_window_start(&self) -> bool {
        matches!(self.current_word(), Some("WINDOW" | "SUBWINDOW"))
            || (matches!(
                self.current_word(),
                Some("FLOATING" | "STANDARD" | "INITIAL" | "INDEPENDENT")
            ) && self.peek_word_at(1, "WINDOW"))
    }

    /// Returns `true` at the end of a `DISPLAY WINDOW` or `DISPLAY MESSAGE` statement.
    #[must_use]
    pub(super) fn at_gui_display_end(&self) -> bool {
        self.at_end_or_period()
            || (self.current_word() != Some("TITLE") && self.at_clause_boundary(&["END-DISPLAY"]))
    }

    /// Parses ACUCOBOL `DISPLAY ... WINDOW` / `SUBWINDOW`, validating `POP-UP AREA` handle kinds.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `DISPLAY`.
    pub(super) fn parse_display_window_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("GRAPHICAL WINDOW is not implemented"),
        ));
        while !self.at_gui_display_end() {
            if self.consume_word("POP-UP") {
                let _ignored = self.consume_word("AREA");
                let _ignored = self.consume_word("IS");
                if self.peek().kind == TokenKind::Eq {
                    self.advance();
                }
                if let Some((h_sym, h_sp, _)) = self.eat_word()
                    && matches!(
                        self.handle_items.get(&h_sym),
                        Some(
                            crate::parser::HandleSubkind::Thread
                                | crate::parser::HandleSubkind::Menu
                                | crate::parser::HandleSubkind::Control
                        )
                    )
                {
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0003Syntax,
                        Some(h_sp),
                        String::from("HANDLE must be either a generic or a WINDOW HANDLE or X(10)"),
                    ));
                }
                continue;
            }
            self.advance();
        }
        let _ignored = self.consume_word("END-DISPLAY");
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Checks whether the cursor sits at ACUCOBOL `DISPLAY MESSAGE [BOX] ...` (and `MESSAGE` is not a variable).
    #[must_use]
    pub(super) fn at_display_message_start(&self) -> bool {
        match self.peek().kind {
            TokenKind::Word { sym, .. } => {
                self.kw_str(sym) == "MESSAGE" && !self.declared_data_names.contains(&sym)
            }
            _ => false,
        }
    }

    /// Parses ACUCOBOL `DISPLAY MESSAGE [BOX] ...`, emitting the `Unfinished` diagnostic.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `DISPLAY`.
    pub(super) fn parse_display_message_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        let _ignored = self.consume_word("BOX");
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from(
                "handling of DISPLAY MESSAGE is unfinished; implementation is likely to be changed",
            ),
        ));
        while !self.at_gui_display_end() {
            self.advance();
        }
        let _ignored = self.consume_word("END-DISPLAY");
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Consumes `UPON <device>` or `[WITH] [NO] ADVANCING` inside `DISPLAY`, returning `true` if matched.
    ///
    /// # Arguments
    ///
    /// * `acc` - Mutable `DISPLAY` statement parse accumulator.
    pub(super) fn try_parse_display_upon_or_advancing(
        &mut self,
        acc: &mut DisplayParseAccum,
    ) -> bool {
        if self.consume_word("UPON") {
            if let Some((dev, dev_sp, _)) = self.eat_word() {
                let dev_s = self.sym_str(dev);
                if matches!(dev_s, "CRT" | "CRT-UNDER") {
                    acc.screen_syntax = ScreenSyntaxPresence::Seen;
                }
                acc.upon = Some(dev);
                if !self.at_clause_boundary(&["END-DISPLAY"])
                    && !self.at_word("WITH")
                    && !self.at_word("NO")
                    && !self.at_event_offset(0, &["EXCEPTION"])
                    && let Some(last) = acc.items.last_mut()
                    && last.upon.is_none()
                {
                    last.upon = Some((dev, dev_sp));
                } else {
                    acc.trailing_upon = Some((dev, dev_sp));
                }
            }
            return true;
        }
        if self.at_word("NO") && self.peek_word_at(1, "ADVANCING") {
            self.advance();
            self.advance();
            acc.advancing = DisplayAdvancing::NoAdvancing;
            acc.no_advancing_span = Some(self.current_span());
            return true;
        }
        if self.at_word("WITH") && (self.peek_word_at(1, "NO") || self.peek_word_at(1, "ADVANCING"))
        {
            self.advance();
            if self.consume_word("NO") {
                let _ignored = self.consume_word("ADVANCING");
                acc.advancing = DisplayAdvancing::NoAdvancing;
                acc.no_advancing_span = Some(self.current_span());
            } else {
                let _ignored = self.consume_word("ADVANCING");
            }
            return true;
        }
        false
    }

    /// Parses a single `DISPLAY` operand without letting Pratt `+`/`-` eat `LINE + 1` or `,`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_display_operand_expr(&mut self) -> Result<Expr> {
        self.in_fn_arg_list = self.in_fn_arg_list.saturating_add(1);
        let res = self.parse_expr();
        self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
        res
    }

    /// Parses trailing screen clauses belonging to a single `DISPLAY` operand.
    ///
    /// # Arguments
    ///
    /// * `item_clauses` - Destination vector for operand-scoped screen clauses.
    /// * `leading_clauses` - Destination vector for next-item leading position clauses.
    /// * `screen_syntax` - Updated to [`ScreenSyntaxPresence::Seen`] when any M19 screen clause is parsed.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if subordinate expression parsing fails.
    pub(super) fn parse_display_item_trailing_clauses(
        &mut self,
        item_clauses: &mut Vec<ScreenClauseAst>,
        leading_clauses: &mut Vec<ScreenClauseAst>,
        screen_syntax: &mut ScreenSyntaxPresence,
    ) -> Result<()> {
        while !self.at_clause_boundary(&["END-DISPLAY"])
            && !self.at_event_offset(
                0,
                &[
                    "EXCEPTION",
                    "INVALID",
                    "OVERFLOW",
                    "END",
                    "EOP",
                    "END-OF-PAGE",
                ],
            )
        {
            if self.at_word("UPON")
                || (self.at_word("NO") && self.peek_word_at(1, "ADVANCING"))
                || (self.at_word("WITH")
                    && (self.peek_word_at(1, "NO") || self.peek_word_at(1, "ADVANCING")))
            {
                break;
            }
            if let Some(ms_pos) = self.try_parse_ms_position_clause()? {
                *screen_syntax = ScreenSyntaxPresence::Seen;
                leading_clauses.push(ms_pos);
                break;
            }
            let sub_sp = self.current_span();
            if let Some(sc) =
                self.try_parse_common_screen_attr_clause(sub_sp, ScreenClauseSite::AcceptOrDisplay)?
            {
                *screen_syntax = ScreenSyntaxPresence::Seen;
                item_clauses.push(sc);
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Parses `ACCEPT` supporting system/console registers, `ACCEPT OMITTED`, and M19 screen clauses.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening `ACCEPT` verb span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_accept_stmt_m19(&mut self, start: SourceSpan) -> Result<Stmt> {
        let mut clauses = Vec::new();
        while let Some(ms_pos) = self.try_parse_ms_position_clause()? {
            clauses.push(ms_pos);
        }
        if self.consume_word("OMITTED") {
            let mut from_crt = false;
            self.parse_accept_screen_tail(&mut clauses, &mut from_crt)?;
            let handlers =
                self.parse_generic_event_handlers(&["EXCEPTION", "ESCAPE"], "END-ACCEPT")?;
            let _ignored = self.consume_word("END-ACCEPT");
            let span = start.merge(self.current_span());
            return Ok(Stmt::AcceptOmitted(Box::new(ScreenAcceptStmtAst {
                target: ScreenAcceptTargetAst::Omitted(start),
                clauses,
                from_crt,
                handlers,
                span,
            })));
        }

        let target = self.parse_data_ref()?;
        if clauses.is_empty()
            && (self.consume_word_pair("MESSAGE", "COUNT") || self.consume_word("COUNT"))
        {
            return Ok(self.finish_comm_accept_count_stmt(target, start));
        }
        let mut source = AcceptSource::InputDevice(None);
        let mut from_crt = false;
        let mut is_non_screen_from = false;

        if clauses.is_empty() && self.consume_word("FROM") {
            self.parse_accept_from_clause(&mut source, &mut from_crt, &mut is_non_screen_from)?;
        }

        if !is_non_screen_from {
            self.parse_accept_screen_tail(&mut clauses, &mut from_crt)?;
            if from_crt {
                source = AcceptSource::Screen;
            }
        }

        let handlers = self.parse_generic_event_handlers(&["EXCEPTION", "ESCAPE"], "END-ACCEPT")?;
        let _ignored = self.consume_word("END-ACCEPT");
        let span = start.merge(self.current_span());
        let screen_ext = if !clauses.is_empty() || from_crt {
            Some(Box::new(ScreenAcceptStmtAst {
                target: ScreenAcceptTargetAst::Item(target.clone()),
                clauses,
                from_crt,
                handlers: handlers.clone(),
                span,
            }))
        } else {
            None
        };
        Ok(Stmt::Accept {
            target,
            source,
            screen_ext,
            handlers,
            span,
        })
    }

    /// Parses `FROM <register | device | CRT>` on an `ACCEPT` statement.
    ///
    /// # Arguments
    ///
    /// * `source` - Output [`AcceptSource`] slot.
    /// * `from_crt` - Set to `true` when `FROM CRT` is specified.
    /// * `is_non_screen_from` - Set to `true` for date/time/environment/console `FROM` sources.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if date/time qualifier parsing fails.
    pub(super) fn parse_accept_from_clause(
        &mut self,
        source: &mut AcceptSource,
        from_crt: &mut bool,
        is_non_screen_from: &mut bool,
    ) -> Result<()> {
        if self.consume_word("ESCAPE") {
            let _ignored = self.consume_word("KEY");
            let sym = self.interner.intern("ESCAPE-KEY")?;
            *source = AcceptSource::ProcessInfo(sym);
            *is_non_screen_from = true;
        } else if self.consume_word_pair("EXCEPTION", "STATUS") {
            let sym = self.interner.intern("EXCEPTION-STATUS")?;
            *source = AcceptSource::ProcessInfo(sym);
            *is_non_screen_from = true;
        } else if self.consume_word_pair("USER", "NAME") {
            let sym = self.interner.intern("USER-NAME")?;
            *source = AcceptSource::ProcessInfo(sym);
            *is_non_screen_from = true;
        } else if self.consume_word("ENVIRONMENT") {
            if !self.at_clause_boundary(&["END-ACCEPT"])
                && !self.at_event_offset(0, &["EXCEPTION", "ESCAPE"])
                && !self.at_not_event_offset(&["EXCEPTION", "ESCAPE"])
            {
                let env_expr = self.parse_expr()?;
                *source = AcceptSource::EnvironmentVar(Box::new(env_expr));
            } else {
                let sym = self.interner.intern("ENVIRONMENT-VALUE")?;
                *source = AcceptSource::ProcessInfo(sym);
            }
            *is_non_screen_from = true;
        } else if let Some((src_sym, src_sp, _)) = self.eat_word() {
            let s = self.sym_str(src_sym).to_owned();
            if s == "DAY-OF-WEEK" {
                self.reject_in_pre_cobol85("ACCEPT FROM DAY-OF-WEEK", src_sp);
            }
            if matches!(
                s.as_str(),
                "DATE" | "DAY" | "DAY-OF-WEEK" | "TIME" | "MICROSECOND-TIME"
            ) {
                let final_sym = if self.at_word("YYYYMMDD") || self.at_word("YYYYDDD") {
                    let fmt_sym = self.eat_word().map_or(src_sym, |t| t.0);
                    let combined = format!("{s} {}", self.sym_str(fmt_sym));
                    self.interner.intern(&combined)?
                } else {
                    src_sym
                };
                *source = AcceptSource::SystemClock(final_sym);
                *is_non_screen_from = true;
            } else if !self.word_directives.unreserved_syms.contains(&src_sym)
                && matches!(
                    s.as_str(),
                    "ARGUMENT-NUMBER"
                        | "ARGUMENT-VALUE"
                        | "COMMAND-LINE"
                        | "ENVIRONMENT-NAME"
                        | "ENVIRONMENT-VALUE"
                        | "LINES"
                        | "COLUMNS"
                )
            {
                if matches!(s.as_str(), "COMMAND-LINE" | "ARGUMENT-VALUE")
                    && self.peek().kind == TokenKind::LParen
                {
                    self.enter_paren();
                    let idx_expr = self.parse_expr()?;
                    let _ignored = self.exit_paren();
                    *source = AcceptSource::ArgumentAt(Box::new(idx_expr));
                } else {
                    *source = AcceptSource::ProcessInfo(src_sym);
                }
                *is_non_screen_from = true;
            } else if s == "CRT" {
                *source = AcceptSource::Screen;
                *from_crt = true;
            } else {
                *source = AcceptSource::InputDevice(Some(src_sym));
                *is_non_screen_from = true;
            }
        }
        Ok(())
    }

    /// Parses trailing screen clauses on `ACCEPT` up to `ON EXCEPTION` / `END-ACCEPT` / next verb.
    ///
    /// # Arguments
    ///
    /// * `clauses` - Clause accumulator.
    /// * `from_crt` - Set to `true` when `FROM CRT` is encountered.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_accept_screen_tail(
        &mut self,
        clauses: &mut Vec<ScreenClauseAst>,
        from_crt: &mut bool,
    ) -> Result<()> {
        while !self.at_clause_boundary(&["END-ACCEPT"])
            && !self.at_event_offset(0, &["EXCEPTION", "ESCAPE"])
            && !self.at_not_event_offset(&["EXCEPTION", "ESCAPE"])
        {
            self.tick()?;
            if self.consume_word_pair("FROM", "CRT") {
                *from_crt = true;
                continue;
            }
            if let Some(ms_pos) = self.try_parse_ms_position_clause()? {
                clauses.push(ms_pos);
                continue;
            }
            let cl_sp = self.current_span();
            if let Some(sc) =
                self.try_parse_common_screen_attr_clause(cl_sp, ScreenClauseSite::AcceptOrDisplay)?
            {
                if matches!(sc, ScreenClauseAst::Timeout { .. }) {
                    let _ignored = self.consume_word("KEY");
                }
                clauses.push(sc);
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Parses `ATTRIBUTE <attr> [IS | TO] {ON | OFF} ...` inside `SET <screen-item> ATTRIBUTE ...`.
    ///
    /// # Arguments
    ///
    /// * `target` - Screen item `DataRef` preceding `ATTRIBUTE`.
    pub(crate) fn try_parse_set_screen_attribute(&mut self, target: DataRef) -> Option<SetAction> {
        if !self.consume_any_word(&["ATTRIBUTE", "ATTRIBUTES"]) {
            return None;
        }
        let mut toggles = Vec::new();
        while !self.at_clause_boundary(&[]) {
            let Some((attr_name, a_sp, _)) = self.eat_word() else {
                break;
            };
            let _ignored = self.consume_any_word(&["IS", "TO"]);
            let enabled = if self.consume_any_word(&["ON", "TRUE"]) {
                true
            } else {
                !self.consume_any_word(&["OFF", "FALSE"])
            };
            toggles.push(SetScreenAttrToggleAst {
                attr_name,
                enabled,
                span: a_sp,
            });
        }
        Some(SetAction::ScreenAttributes { target, toggles })
    }

    /// Returns `true` when `-fregister=COL` is active, treating `COL` as a register rather than `COLUMN`.
    #[must_use]
    pub(crate) fn col_is_custom_register(&self) -> bool {
        self.dialect.custom_registers.contains("COL")
    }

    /// Returns `true` when ACU/Gnu `CONVERSION` screen clause keyword is reserved in the active dialect.
    #[must_use]
    pub(crate) fn is_screen_conversion_reserved(&self) -> bool {
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && self.word_directives.unreserved_syms.contains(&sym)
        {
            return false;
        }
        !matches!(
            self.dialect.base_dialect,
            Dialect::Cobol85
                | Dialect::Cobol2002
                | Dialect::Cobol2014
                | Dialect::Cobol2023
                | Dialect::Ibm
        ) || self.dialect.explicit_reserved_words.contains("CONVERSION")
    }

    /// Consumes an unsigned integer token and returns `(value, span)`.
    pub(crate) fn eat_u32_with_span(&mut self) -> Option<(u32, SourceSpan)> {
        self.skip_separators();
        let tok = self.peek();
        if let TokenKind::IntegerLit(sym) = tok.kind {
            let v = self.sym_str(sym).parse::<u32>().ok()?;
            let sp = tok.span;
            self.advance();
            Some((v, sp))
        } else {
            None
        }
    }

    /// Consumes an unsigned or `+`-prefixed integer magnitude.
    pub(super) fn eat_signed_or_u32_abs(&mut self) -> Option<u32> {
        self.skip_separators();
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let s = self.sym_str(sym).trim_start_matches('+');
            let v = s.parse::<u32>().ok()?;
            self.advance();
            Some(v)
        } else {
            None
        }
    }

    /// Consumes a signed or unsigned `i64` integer literal.
    pub(super) fn eat_i64_lit(&mut self) -> Option<i64> {
        self.skip_separators();
        let sign = if self.peek().kind == TokenKind::Minus {
            self.advance();
            -1_i64
        } else {
            if self.peek().kind == TokenKind::Plus {
                self.advance();
            }
            1_i64
        };
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let v = self.sym_str(sym).parse::<i64>().ok()?;
            self.advance();
            Some(sign.saturating_mul(v))
        } else {
            None
        }
    }

    /// Returns `true` when at `NOT [ON] <event_kw>`.
    ///
    /// # Arguments
    ///
    /// * `event_kws` - Event keywords (`EXCEPTION`, `ESCAPE`, etc.) to match after `NOT [ON]`.
    #[must_use]
    pub(super) fn at_not_event_offset(&self, event_kws: &[&str]) -> bool {
        self.at_word("NOT") && self.at_event_offset(1, event_kws)
    }

    /// Returns `true` at statement/handler boundaries in extended `DISPLAY`/`ACCEPT`.
    #[must_use]
    pub(super) fn at_screen_io_boundary(&self) -> bool {
        self.at_clause_boundary(&["END-DISPLAY", "END-ACCEPT"])
            || self.at_event_offset(
                0,
                &[
                    "EXCEPTION",
                    "ESCAPE",
                    "INVALID",
                    "OVERFLOW",
                    "END",
                    "END-OF-PAGE",
                    "EOP",
                ],
            )
            || self.at_not_event_offset(&[
                "EXCEPTION",
                "ESCAPE",
                "INVALID",
                "OVERFLOW",
                "END",
                "END-OF-PAGE",
                "EOP",
            ])
            || self.at_word("UPON")
    }

    /// Returns `true` when a bare `LINE` or `COLUMN` clause in `DISPLAY`/`ACCEPT` has no coordinate expression.
    ///
    /// # Arguments
    ///
    /// * `axis` - Whether `LINE` or `COLUMN` is checking for the start of the next clause.
    #[must_use]
    pub(super) fn at_screen_io_coord_end(&self, axis: ScreenCoordAxis) -> bool {
        self.at_screen_io_boundary()
            || matches!(
                self.current_word(),
                Some(
                    "LINE"
                        | "AT"
                        | "WITH"
                        | "HIGHLIGHT"
                        | "LOWLIGHT"
                        | "BLINK"
                        | "REVERSE-VIDEO"
                        | "REVERSED"
                        | "UNDERLINE"
                        | "OVERLINE"
                        | "LEFTLINE"
                        | "RIGHTLINE"
                        | "GRID"
                        | "BELL"
                        | "BEEP"
                        | "BLANK"
                        | "ERASE"
                        | "AUTO"
                        | "AUTO-SKIP"
                        | "AUTOTERMINATE"
                        | "SECURE"
                        | "NO-ECHO"
                        | "REQUIRED"
                        | "EMPTY-CHECK"
                        | "FULL"
                        | "LENGTH-CHECK"
                        | "UPDATE"
                        | "DEFAULT"
                        | "PROMPT"
                        | "SIZE"
                        | "CURSOR"
                        | "MODE"
                        | "SCROLL"
                        | "TIME-OUT"
                        | "TIMEOUT"
                        | "FOREGROUND-COLOR"
                        | "FOREGROUND-COLOUR"
                        | "BACKGROUND-COLOR"
                        | "BACKGROUND-COLOUR"
                        | "COLOR"
                        | "COLOUR"
                        | "CONTROL"
                        | "NO"
                )
            )
            || (self.is_screen_conversion_reserved() && self.current_word() == Some("CONVERSION"))
            || (axis == ScreenCoordAxis::Line
                && (self.at_word("COLUMN")
                    || (!self.col_is_custom_register()
                        && matches!(self.current_word(), Some("COL" | "POS")))))
    }
}

/// Returns `true` if `w` starts an `RD`-level clause.
///
/// # Arguments
///
/// * `w` - Optional uppercase word at the current token position.
#[must_use]
pub(super) fn is_rd_clause_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "GLOBAL"
                | "CODE"
                | "CONTROL"
                | "CONTROLS"
                | "PAGE"
                | "LINE"
                | "COL"
                | "COLS"
                | "COLUMN"
                | "COLUMNS"
                | "HEADING"
                | "FIRST"
                | "LAST"
                | "FOOTING"
                | "IS"
                | "ARE"
        )
    )
}

/// Returns `true` if `w` starts a `01`..`49` `REPORT SECTION` clause rather than an item name.
///
/// # Arguments
///
/// * `w` - Optional uppercase word at the current token position.
#[must_use]
pub(super) fn is_report_clause_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "TYPE"
                | "LINE"
                | "LINES"
                | "NEXT"
                | "COLUMN"
                | "COL"
                | "COLUMNS"
                | "COLS"
                | "LEFT"
                | "CENTER"
                | "CENTRE"
                | "RIGHT"
                | "PIC"
                | "PICTURE"
                | "SOURCE"
                | "SUM"
                | "VALUE"
                | "VALUES"
                | "GROUP"
                | "PRESENT"
                | "ABSENT"
                | "NOT"
                | "USAGE"
                | "SIGN"
                | "LEADING"
                | "TRAILING"
                | "JUSTIFIED"
                | "JUST"
                | "BLANK"
                | "OCCURS"
                | "STEP"
                | "VARYING"
                | "DISPLAY"
                | "NATIONAL"
                | "UTF-8"
                | "COMP"
                | "COMP-3"
                | "COMP-4"
                | "COMP-5"
                | "BINARY"
                | "PACKED-DECIMAL"
        )
    )
}

/// Returns `true` if `w` names an ACUCOBOL graphical control type in `SCREEN SECTION`.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
pub(super) fn is_graphical_control_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "LIST-BOX"
                | "ENTRY-FIELD"
                | "PUSH-BUTTON"
                | "LABEL"
                | "CHECK-BOX"
                | "RADIO-BUTTON"
                | "COMBO-BOX"
                | "FRAME"
                | "BAR"
                | "TAB-CONTROL"
                | "TREE-VIEW"
                | "WEB-BROWSER"
                | "STATUS-BAR"
                | "SCROLL-BAR"
                | "BITMAP"
                | "ACTIVE-X"
        )
    )
}

/// Returns `true` if `w` (or implicit string literal `tok`) starts a `SCREEN SECTION` clause.
///
/// # Arguments
///
/// * `w` - Optional uppercase word at the current token position.
/// * `tok` - Current [`crate::token::Token`] for string-literal detection.
#[must_use]
pub(super) fn is_screen_clause_starter(w: Option<&str>, tok: &crate::token::Token) -> bool {
    if matches!(tok.kind, TokenKind::StringLit { .. })
        || is_bare_usage_keyword(w)
        || is_graphical_control_keyword(w)
    {
        return true;
    }
    matches!(
        w,
        Some(
            "PIC"
                | "PICTURE"
                | "LINE"
                | "LINES"
                | "CLINE"
                | "CLINES"
                | "CCOL"
                | "CSIZE"
                | "COLUMN"
                | "COL"
                | "POS"
                | "AT"
                | "VALUE"
                | "VALUES"
                | "FROM"
                | "TO"
                | "USING"
                | "BLANK"
                | "ERASE"
                | "BELL"
                | "BEEP"
                | "HIGHLIGHT"
                | "LOWLIGHT"
                | "BLINK"
                | "REVERSE-VIDEO"
                | "REVERSED"
                | "REVERSE"
                | "UNDERLINE"
                | "OVERLINE"
                | "LEFTLINE"
                | "RIGHTLINE"
                | "GRID"
                | "3-D"
                | "UNSORTED"
                | "BOXED"
                | "EXCEPTION-VALUE"
                | "AUTO"
                | "AUTO-SKIP"
                | "AUTOTERMINATE"
                | "TAB"
                | "SECURE"
                | "NO-ECHO"
                | "OFF"
                | "REQUIRED"
                | "EMPTY-CHECK"
                | "FULL"
                | "LENGTH-CHECK"
                | "PROMPT"
                | "UPDATE"
                | "NO"
                | "DEFAULT"
                | "LOWER"
                | "UPPER"
                | "PROTECTED"
                | "ZERO-FILL"
                | "INITIAL"
                | "SIZE"
                | "FOREGROUND-COLOR"
                | "FOREGROUND-COLOUR"
                | "BACKGROUND-COLOR"
                | "BACKGROUND-COLOUR"
                | "COLOR"
                | "COLOUR"
                | "CONTROL"
                | "SCROLL"
                | "TIME-OUT"
                | "TIMEOUT"
                | "MODE"
                | "CONVERSION"
                | "CURSOR"
                | "SIGN"
                | "LEADING"
                | "TRAILING"
                | "JUSTIFIED"
                | "JUST"
                | "OCCURS"
                | "USAGE"
                | "WITH"
        )
    )
}

/// Returns `true` if a reserved word is a valid expression prefix/register (`FUNCTION`, `LENGTH`, etc.).
///
/// # Arguments
///
/// * `w` - Uppercase token text to classify.
#[must_use]
pub(super) fn is_valid_reserved_expr_starter(w: &str) -> bool {
    match_figurative_word(w).is_some()
        || matches!(
            w,
            "ALL"
                | "FUNCTION"
                | "LENGTH"
                | "BYTE-LENGTH"
                | "ADDRESS"
                | "RETURN-CODE"
                | "TALLY"
                | "SORT-RETURN"
                | "LINAGE-COUNTER"
                | "LINE-COUNTER"
                | "PAGE-COUNTER"
                | "NUMBER-OF-CALL-PARAMETERS"
                | "COB-CRT-STATUS"
                | "XML-CODE"
                | "XML-EVENT"
                | "XML-TEXT"
                | "XML-NTEXT"
                | "XML-INFORMATION"
                | "JSON-CODE"
                | "JSON-STATUS"
                | "EXCEPTION-OBJECT"
        )
}

/// Maps standard COBOL color keywords (`BLACK`..`WHITE`) to `"0"`..`"7"`.
///
/// # Arguments
///
/// * `w` - Uppercase color keyword.
#[must_use]
pub(super) fn named_screen_color_digit(w: &str) -> Option<&'static str> {
    match w {
        "BLACK" => Some("0"),
        "BLUE" => Some("1"),
        "GREEN" => Some("2"),
        "CYAN" => Some("3"),
        "RED" => Some("4"),
        "MAGENTA" => Some("5"),
        "BROWN" | "YELLOW" => Some("6"),
        "WHITE" => Some("7"),
        _ => None,
    }
}
