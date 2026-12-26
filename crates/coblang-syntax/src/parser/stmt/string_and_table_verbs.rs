//! Cohesive `string_and_table_verbs` submodule for `stmt`.

use super::is_verb_starter;
use crate::ast::data_div::KeyOrder;
use crate::ast::proc_div::DataRef;
use crate::ast::proc_div::{
    EventHandlers, Expr, FileRetryPhrase, LocaleDefaultKind, LocaleSourceAst, PerformControl,
    PerformTestPosition, PerformVaryingClause, QualifiedName, ReadDirection, ReadLockSpec,
    RewriteLockSpec, SearchMode, SetAction, StartPositionSpec, StepDirection, Stmt, StopKind,
    TruthValue, WriteTargetMode,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};

impl Parser<'_> {
    /// Parses `[FOREVER | [FOR] <expr> [SECOND | SECONDS | TIMES]]` immediately following `RETRY`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Uppercase keywords terminating the `RETRY` clause when no count expression is present.
    ///
    /// # Errors
    ///
    /// Propagates expression parsing errors.
    pub(super) fn parse_retry_phrase(&mut self, stop_words: &[&str]) -> Result<FileRetryPhrase> {
        if self.consume_word("FOREVER") {
            return Ok(FileRetryPhrase::Forever);
        }
        let _ignored = self.consume_word("FOR");
        if self.at_clause_boundary(stop_words) {
            return Ok(FileRetryPhrase::Forever);
        }
        let count = self.parse_expr()?;
        if self.consume_any_word(&["SECOND", "SECONDS"]) {
            Ok(FileRetryPhrase::Seconds(count))
        } else {
            let _ignored = self.consume_word("TIMES");
            Ok(FileRetryPhrase::Times(count))
        }
    }

    /// Parses inline (`PERFORM [control] body END-PERFORM`) and out-of-line (`PERFORM p1 [THRU p2] [control]`) `PERFORM`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `PERFORM` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_perform_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        if self.at_word("THREAD") {
            return self.parse_perform_thread_stmt(start);
        }
        if self.at_word("ASYNC") {
            return self.parse_leading_async_perform(start);
        }
        if self.starts_inline_perform() {
            self.reject_in_pre_cobol85("inline PERFORM", start);
            let control = self.parse_perform_control()?;
            self.inline_perform_depth = self.inline_perform_depth.saturating_add(1);
            let body_res = self.parse_stmt_block(&["END-PERFORM"]);
            self.inline_perform_depth = self.inline_perform_depth.saturating_sub(1);
            let body = body_res?;
            let end_sp = self.current_span();
            if self.consume_scope_terminator("END-PERFORM") {
                if body.is_empty() {
                    self.emit_configured_missing_statement(end_sp, "inline PERFORM");
                }
            } else if body.is_empty() && self.is_explicitly_relaxed() && self.at_period() {
                self.emit_configured_missing_statement(end_sp, "inline PERFORM");
            } else {
                self.emit_syntax_error(end_sp, "syntax error, unexpected ., expecting END-PERFORM");
            }
            Ok(Stmt::PerformInline {
                control,
                body,
                span: start.merge(self.current_span()),
            })
        } else {
            let (proc_start, thru) = self.parse_proc_range()?;
            if let Some(target) = self.try_parse_async_clause(&["END-PERFORM"])? {
                return Ok(self.finish_out_of_line_async_perform(start, proc_start, thru, target));
            }
            let control = self.parse_perform_control()?;
            if self.inline_perform_depth == 0 {
                let _ignored = self.consume_scope_terminator("END-PERFORM");
            }
            Ok(Stmt::PerformOutofLine {
                start: proc_start,
                thru,
                control,
                span: start.merge(self.current_span()),
            })
        }
    }

    /// Checks whether the tokens right after `PERFORM` begin an inline `PERFORM` rather than a procedure name.
    #[must_use]
    pub(super) fn starts_inline_perform(&self) -> bool {
        // `PERFORM 5 TIMES body... END-PERFORM` vs `PERFORM 0100.` (`0100` is an integer paragraph name!).
        if matches!(self.peek().kind, TokenKind::IntegerLit(_)) {
            return self.peek_word_at(1, "TIMES")
                && !self.peek_at(2).is_some_and(|t| t.kind == TokenKind::Period);
        }
        let Some(cw) = self.current_word() else {
            return true;
        };
        if matches!(
            cw,
            "UNTIL" | "VARYING" | "WITH" | "TEST" | "END-PERFORM" | "FOREVER"
        ) || is_verb_starter(Some(cw))
        {
            return true;
        }
        // `PERFORM WS-COUNT [(sub...)] TIMES body... END-PERFORM` where `TIMES` is followed by inline statements!
        if let Some(after_times_idx) = self.find_inline_times_after_data_ref() {
            let after_w = self.tokens.get(after_times_idx).and_then(|t| {
                if let TokenKind::Word { sym, .. } = t.kind {
                    Some(self.sym_str(sym))
                } else {
                    None
                }
            });
            return is_verb_starter(after_w) || after_w == Some("END-PERFORM");
        }
        false
    }

    /// Scans past `<ident> [IN/OF <ident> ...] [(sub...)]` to locate a following `TIMES` keyword,
    /// returning the raw token index immediately after `TIMES`.
    #[must_use]
    pub(super) fn find_inline_times_after_data_ref(&self) -> Option<usize> {
        let mut idx = self.pos + 1;
        if matches!(self.current_word(), Some("LENGTH" | "BYTE-LENGTH"))
            && let Some(TokenKind::Word { sym, .. }) = self.tokens.get(idx).map(|t| &t.kind)
            && !matches!(self.sym_str(*sym), "IN" | "OF" | "TIMES")
        {
            idx += 1;
        }
        while let Some(TokenKind::Word { sym, .. }) = self.tokens.get(idx).map(|t| &t.kind) {
            if !matches!(self.sym_str(*sym), "IN" | "OF") {
                break;
            }
            idx += 1;
            if !matches!(
                self.tokens.get(idx).map(|t| &t.kind),
                Some(TokenKind::Word { .. })
            ) {
                return None;
            }
            idx += 1;
        }
        while self
            .tokens
            .get(idx)
            .is_some_and(|t| t.kind == TokenKind::LParen)
        {
            let mut depth = 1_u32;
            idx += 1;
            while let Some(tok) = self.tokens.get(idx) {
                match tok.kind {
                    TokenKind::LParen => depth += 1,
                    TokenKind::RParen => {
                        depth -= 1;
                        if depth == 0 {
                            idx += 1;
                            break;
                        }
                    }
                    TokenKind::Period | TokenKind::Eof => return None,
                    _ => {}
                }
                idx += 1;
            }
        }
        if matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Word { sym, .. }) if self.sym_str(*sym) == "TIMES"
        ) {
            Some(idx + 1)
        } else {
            None
        }
    }

    /// Parses `[n TIMES | [WITH TEST BEFORE|AFTER] {UNTIL {EXIT | cond} | VARYING ...}]`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_perform_control(&mut self) -> Result<PerformControl> {
        let mut test_pos = PerformTestPosition::Before;
        let test_sp = self.current_span();
        let _ignored = self.consume_word("WITH");
        if self.consume_word("TEST") {
            self.reject_in_pre_cobol85("PERFORM WITH TEST BEFORE/AFTER", test_sp);
            if self.consume_word("AFTER") {
                test_pos = PerformTestPosition::After;
            } else {
                let _ignored = self.consume_word("BEFORE");
            }
        }
        if self.consume_word("FOREVER") {
            let f_sp = self.current_span();
            return Ok(PerformControl::Until {
                test_pos,
                condition: crate::ast::proc_div::Condition::BooleanConst {
                    value: TruthValue::False,
                    span: f_sp,
                },
            });
        }
        if self.consume_word("UNTIL") {
            let condition = if self.consume_word("EXIT") {
                crate::ast::proc_div::Condition::BooleanConst {
                    value: TruthValue::False,
                    span: self.current_span(),
                }
            } else {
                self.parse_condition()?
            };
            return Ok(PerformControl::Until {
                test_pos,
                condition,
            });
        }
        if self.consume_word("VARYING") {
            let mut clauses = vec![self.parse_varying_clause()?];
            while self.at_word("AFTER") {
                let aft_sp = self.current_span();
                self.advance();
                clauses.push(self.parse_varying_clause()?);
                if clauses.len() == 4 {
                    self.reject_in_pre_cobol85(
                        "more than two AFTER clauses in PERFORM VARYING",
                        aft_sp,
                    );
                }
            }
            return Ok(PerformControl::Varying { test_pos, clauses });
        }
        // Check `<expr> TIMES`
        if !self.at_clause_boundary(&[]) {
            let saved = self.pos;
            let count_expr = self.parse_expr()?;
            if self.consume_word("TIMES") {
                self.validate_perform_times_expr(&count_expr);
                return Ok(PerformControl::Times(count_expr));
            }
            self.pos = saved;
        }
        Ok(PerformControl::Once)
    }

    /// Diagnoses invalid `PERFORM <name>(...) TIMES` when `<name>` is not a declared table item.
    ///
    /// # Arguments
    ///
    /// * `count_expr` - Parsed repetition count expression before `TIMES`.
    pub(super) fn validate_perform_times_expr(&mut self, count_expr: &Expr) {
        if let Expr::Data(dref) = count_expr
            && (!dref.subscripts.is_empty() || dref.refmod.is_some())
            && !self.declared_data_names.contains(&dref.name.base)
        {
            self.emit_syntax_error(dref.span, "syntax error, unexpected (");
        }
    }

    /// Parses `counter FROM expr [BY expr] UNTIL cond`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_varying_clause(&mut self) -> Result<PerformVaryingClause> {
        let counter = self.parse_data_ref()?;
        let _ignored = self.consume_word("FROM");
        let from = self.parse_expr()?;
        let by = if self.consume_word("BY") {
            self.parse_expr()?
        } else {
            let sp = self.current_span();
            if self.dialect.base_dialect == coblang_common::Dialect::Cobol85
                && self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Strict
            {
                self.emit_syntax_error(
                    sp,
                    "PERFORM VARYING without BY phrase does not conform to COBOL 85",
                );
            }
            let one_sym = self.interner.intern("1")?;
            Expr::Literal {
                atom: crate::ast::data_div::ValueAtom::Integer(one_sym),
                span: sp,
            }
        };
        let _ignored = self.consume_word("UNTIL");
        let until = self.parse_condition()?;
        Ok(PerformVaryingClause {
            counter,
            from,
            by,
            until,
        })
    }

    /// Parses `proc-1 [{THRU | THROUGH} proc-2]`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_proc_range(&mut self) -> Result<(QualifiedName, Option<QualifiedName>)> {
        let p1 = self.parse_qualified_name()?;
        let p2 = if self.consume_any_word(&["THRU", "THROUGH"]) {
            Some(self.parse_qualified_name()?)
        } else {
            None
        };
        Ok((p1, p2))
    }

    /// Parses `RAISE [EXCEPTION ec-name | obj]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RAISE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_raise_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::EcException, "RAISE", start);
        self.advance();
        let _ignored = self.consume_word("EXCEPTION");
        let target = if self.at_clause_boundary(&[]) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        Ok(Stmt::Raise {
            target,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `READ file [NEXT|PREVIOUS] [RECORD] [INTO dst] [KEY IS k] [AT END / INVALID KEY ...] [END-READ]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `READ` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_read_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_READ_FILE")?
        };
        let mut direction = if self.consume_word("PREVIOUS") {
            self.reject_in_pre_cobol2002("READ PREVIOUS", start);
            ReadDirection::Previous
        } else if self.consume_word("NEXT") {
            ReadDirection::ExplicitNext
        } else {
            ReadDirection::NextOrDefault
        };
        let _ignored = self.consume_word("RECORD");
        let mut into = None;
        let mut key = None;
        let mut lock_mode = ReadLockSpec::Default;
        let mut retry = FileRetryPhrase::None;

        while !self.at_clause_boundary(&["AT", "END", "INVALID", "NOT", "END-READ"]) {
            if self.consume_word("INTO") {
                into = Some(self.parse_data_ref()?);
            } else if self.consume_word("KEY") {
                let _ignored = self.consume_word("IS");
                key = Some(self.parse_data_ref()?);
                direction = ReadDirection::Random;
            } else if self.consume_word("IGNORING") || self.consume_word("IGNORE") {
                let _ignored = self.consume_word("LOCK");
                lock_mode = ReadLockSpec::IgnoreLock;
            } else if self.consume_word("WITH") {
                if self.consume_word("NO") {
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = ReadLockSpec::WithNoLock;
                } else if self.consume_word("KEPT") {
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = ReadLockSpec::WithKeptLock;
                } else if self.consume_word("LOCK") {
                    lock_mode = ReadLockSpec::WithLock;
                } else {
                    let _ignored = self.consume_word("WAIT");
                }
            } else if self.consume_word_pair("NO", "LOCK") {
                lock_mode = ReadLockSpec::WithNoLock;
            } else if self.consume_word("LOCK") {
                lock_mode = ReadLockSpec::WithLock;
            } else if self.consume_word("ADVANCING") {
                let _ignored = self.consume_word("ON");
                if self.consume_word("LOCK") {
                    lock_mode = ReadLockSpec::AdvancingOnLock;
                }
            } else if self.consume_word("RETRY") {
                retry = self.parse_retry_phrase(&[
                    "WITH", "NO", "LOCK", "WAIT", "AT", "END", "INVALID", "NOT", "END-READ",
                ])?;
            } else if self.consume_word("WAIT") {
                // Consume optional WAIT modifier.
            } else {
                break;
            }
        }
        let handlers = self.parse_read_or_return_handlers("END-READ")?;
        let _ignored = self.consume_scope_terminator("END-READ");
        Ok(Stmt::Read {
            file,
            direction,
            into,
            key,
            lock_mode,
            retry,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `RELEASE record [FROM src]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RELEASE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_release_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let record = self.parse_data_ref()?;
        let from = if self.consume_word("FROM") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Stmt::Release {
            record,
            from,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `RESUME [AT NEXT STATEMENT | AT proc-name]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RESUME` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_resume_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::EcException, "RESUME", start);
        self.advance();
        let _ignored = self.consume_word("AT");
        let target = if self.consume_word("NEXT") {
            let _ignored = self.consume_word("STATEMENT");
            None
        } else if !self.at_clause_boundary(&[]) {
            Some(self.parse_qualified_name()?)
        } else {
            None
        };
        Ok(Stmt::Resume {
            target,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `RETURN sd-file [RECORD] [INTO dst] [AT END ...] [END-RETURN]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `RETURN` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_return_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let sd_file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_RETURN_SD")?
        };
        let _ignored = self.consume_word("RECORD");
        let into = if self.consume_word("INTO") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        self.skip_separators();
        let header_end_span = self.current_span();
        let handlers = self.parse_read_or_return_handlers("END-RETURN")?;
        let _ignored = self.consume_scope_terminator("END-RETURN");
        Ok(Stmt::Return {
            sd_file,
            into,
            handlers,
            header_end_span,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `REWRITE record [FROM src] [INVALID KEY ...] [END-REWRITE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `REWRITE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_rewrite_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol74("REWRITE statement", start);
        self.advance();
        let target_mode = if self.consume_word("FILE") {
            self.reject_in_pre_cobol2002("REWRITE FILE", start);
            WriteTargetMode::FileName
        } else {
            WriteTargetMode::RecordName
        };
        let record = self.parse_data_ref()?;
        let from = if self.consume_word("FROM") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        let mut lock_mode = RewriteLockSpec::Default;
        let mut retry = FileRetryPhrase::None;
        while !self.at_clause_boundary(&["INVALID", "ON", "EXCEPTION", "NOT", "END-REWRITE"]) {
            if self.consume_word("RETRY") {
                retry = self.parse_retry_phrase(&[
                    "WITH",
                    "NO",
                    "LOCK",
                    "KEPT",
                    "INVALID",
                    "ON",
                    "EXCEPTION",
                    "NOT",
                    "END-REWRITE",
                ])?;
            } else if self.consume_word("WITH") {
                if self.consume_word("NO") {
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = RewriteLockSpec::WithNoLock;
                } else {
                    let _ignored = self.consume_word("KEPT");
                    let _ignored = self.consume_word("LOCK");
                    lock_mode = RewriteLockSpec::WithKeptLock;
                }
            } else if self.consume_word_pair("NO", "LOCK") {
                lock_mode = RewriteLockSpec::WithNoLock;
            } else if self.consume_word("LOCK") {
                lock_mode = RewriteLockSpec::WithKeptLock;
            } else {
                break;
            }
        }
        let handlers = self.parse_invalid_key_or_exception_handlers("END-REWRITE")?;
        let _ignored = self.consume_scope_terminator("END-REWRITE");
        Ok(Stmt::Rewrite {
            record,
            target_mode,
            from,
            lock_mode,
            retry,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `SEARCH [ALL] table [VARYING idx] [AT END ...] WHEN cond ... [END-SEARCH]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SEARCH` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_search_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::SearchStatement,
            "SEARCH",
            start,
        );
        self.advance();
        let mode = if self.consume_word("ALL") {
            SearchMode::BinaryAll
        } else {
            SearchMode::Serial
        };
        let table = self.parse_data_ref()?;
        let varying = if self.consume_word("VARYING") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let at_end = if self.consume_word_pair("AT", "END") || self.consume_word("END") {
            self.parse_stmt_block(&["WHEN", "END-SEARCH"])?
        } else {
            Vec::new()
        };
        let mut when_arms = Vec::new();
        while self.at_word("WHEN") {
            let when_sp = self.current_span();
            self.advance();
            let cond = self.parse_condition()?;
            let body = self.parse_stmt_block(&["WHEN", "END-SEARCH"])?;
            if mode == SearchMode::BinaryAll && !when_arms.is_empty() {
                self.emit_syntax_error(when_sp, "syntax error, unexpected WHEN");
            } else {
                when_arms.push((cond, body));
            }
        }
        let mut end_sp = self.current_span();
        if self.at_word_pair("AT", "END") || self.at_word("END") {
            let at_sp = self.current_span();
            self.emit_syntax_error(at_sp, "syntax error, unexpected AT END");
            if !self.consume_word_pair("AT", "END") {
                let _ignored = self.consume_word("END");
            }
            let _ignored = self.parse_stmt_block(&["WHEN", "END-SEARCH"])?;
            end_sp = self.current_span();
            if self.at_word("END-SEARCH") {
                self.emit_syntax_error(end_sp, "syntax error, unexpected END-SEARCH");
                self.advance();
            }
        } else if self.at_word("END-SEARCH") {
            end_sp = self.current_span();
            self.advance();
        }
        Ok(Stmt::Search {
            mode,
            table,
            varying,
            at_end,
            when_arms,
            span: start.merge(end_sp),
        })
    }

    /// Parses `SET ...` across index, pointer, `88` condition-name, and switch forms.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SET` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_set_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut actions = Vec::new();

        while !self.at_clause_boundary(&[]) {
            if self.consume_word_pair("LAST", "EXCEPTION") {
                let _ignored = self.consume_word("TO");
                let _ignored = self.consume_word("OFF");
                actions.push(SetAction::LastExceptionOff);
                continue;
            }
            if self.consume_word("ENVIRONMENT") {
                let name = self.parse_expr()?;
                let _ignored = self.consume_word("WITH");
                let _ignored = self.consume_word("TO");
                let value = self.parse_expr()?;
                actions.push(SetAction::Environment { name, value });
                continue;
            }
            if self.consume_word("LOCALE") {
                self.reject_in_pre_cobol2002("SET LOCALE", start);
                actions.push(self.parse_set_locale_action()?);
                continue;
            }
            let mut targets = Vec::new();
            while !self.at_end_or_period()
                && !matches!(
                    self.current_word(),
                    Some("TO" | "UP" | "DOWN" | "FROM" | "ATTRIBUTE" | "ATTRIBUTES")
                )
            {
                targets.push(self.parse_data_ref()?);
            }
            if let Some(first) = targets.first().cloned()
                && let Some(act) = self.try_parse_set_screen_attribute(first)
            {
                actions.push(act);
            } else if self.consume_word("FROM") {
                self.reject_in_pre_cobol2002("SET FROM LOCALE", start);
                let _ignored = self.consume_word("LOCALE");
                let category = if self.at_clause_boundary(&[]) {
                    None
                } else {
                    self.eat_word().map(|t| t.0)
                };
                actions.push(SetAction::FromLocale { targets, category });
            } else if self.consume_word("UP") {
                let _ignored = self.consume_word("BY");
                let amount = self.parse_expr()?;
                actions.push(SetAction::StepIndex {
                    targets,
                    direction: StepDirection::Up,
                    amount,
                });
            } else if self.consume_word("DOWN") {
                let _ignored = self.consume_word("BY");
                let amount = self.parse_expr()?;
                actions.push(SetAction::StepIndex {
                    targets,
                    direction: StepDirection::Down,
                    amount,
                });
            } else if self.consume_word("TO") {
                self.parse_set_to_clause(targets, &mut actions)?;
            } else {
                break;
            }
        }

        Ok(Stmt::Set {
            actions,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the right-hand side of `SET <targets> TO ...` and appends the resulting [`SetAction`].
    ///
    /// # Arguments
    ///
    /// * `targets` - Left-hand target data references.
    /// * `actions` - Output [`SetAction`] accumulator.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_set_to_clause(
        &mut self,
        targets: Vec<DataRef>,
        actions: &mut Vec<SetAction>,
    ) -> Result<()> {
        if self.consume_word("TRUE") {
            actions.push(SetAction::ConditionState {
                targets,
                state: TruthValue::True,
            });
        } else if self.consume_word("FALSE") {
            let cur_sp = self.current_span();
            let f_sp = targets.first().map_or(cur_sp, |t| t.span);
            self.reject_in_pre_cobol2002("SET TO FALSE", f_sp);
            actions.push(SetAction::ConditionState {
                targets,
                state: TruthValue::False,
            });
        } else if self.consume_word("ON") {
            if let Some(first) = targets.first() {
                actions.push(SetAction::SwitchState {
                    switch_name: first.name.base,
                    state: TruthValue::True,
                });
            }
        } else if self.consume_word("OFF") {
            if let Some(first) = targets.first() {
                actions.push(SetAction::SwitchState {
                    switch_name: first.name.base,
                    state: TruthValue::False,
                });
            }
        } else if self.consume_word("ENTRY") {
            let entry = self.parse_expr()?;
            actions.push(SetAction::ToEntry { targets, entry });
        } else if self.at_word("FUNCTION")
            && self
                .tokens
                .get(self.pos + 2)
                .is_none_or(|t| t.kind != TokenKind::LParen)
        {
            self.advance();
            let entry = self.parse_expr()?;
            actions.push(SetAction::ToEntry { targets, entry });
        } else if self.peek_address_of_program_or_entry() {
            let _ignored = self.consume_word("ADDRESS");
            let _ignored = self.consume_word("OF");
            self.advance();
            let entry = self.parse_expr()?;
            actions.push(SetAction::ToEntry { targets, entry });
        } else {
            let value = self.parse_expr()?;
            actions.push(SetAction::ToValue { targets, value });
        }
        Ok(())
    }

    /// Parses `[category] TO {DEFAULT | USER-DEFAULT | SYSTEM-DEFAULT | expr}` after `SET LOCALE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_set_locale_action(&mut self) -> Result<SetAction> {
        let category = if self.at_word("TO") || self.at_end_or_period() {
            None
        } else {
            self.eat_word().map(|t| t.0)
        };
        let _ignored = self.consume_word("TO");
        let source = if self.consume_word("DEFAULT") {
            LocaleSourceAst::DefaultSpec(LocaleDefaultKind::Default)
        } else if self.consume_word("USER-DEFAULT") {
            LocaleSourceAst::DefaultSpec(LocaleDefaultKind::UserDefault)
        } else if self.consume_word("SYSTEM-DEFAULT") {
            LocaleSourceAst::DefaultSpec(LocaleDefaultKind::SystemDefault)
        } else {
            LocaleSourceAst::Expr(self.parse_expr()?)
        };
        Ok(SetAction::SetLocale { category, source })
    }

    /// Returns `true` when positioned at `ADDRESS [OF] {PROGRAM | ENTRY}`.
    #[must_use]
    pub(super) fn peek_address_of_program_or_entry(&self) -> bool {
        if !self.peek_word_at(0, "ADDRESS") {
            return false;
        }
        let next_idx = usize::from(self.peek_word_at(1, "OF"));
        matches!(
            self.peek_word_str_at(1 + next_idx),
            Some("PROGRAM" | "ENTRY" | "FUNCTION")
        )
    }

    /// Parses file `SORT` and ISO 2002+ in-memory table `SORT`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SORT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_sort_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::SortStatement, "SORT", start);
        self.advance();
        let first_ref = self.parse_data_ref()?;
        let keys = self.parse_sort_merge_keys()?;
        let mut duplicates_in_order = TruthValue::False;
        let mut collating_sequence = None;
        let mut using_files = Vec::new();
        let mut input_proc = None;
        let mut giving_files = Vec::new();
        let mut output_proc = None;

        while !self.at_clause_boundary(&[]) {
            let _ignored = self.consume_word("WITH");
            if self.consume_word("DUPLICATES") {
                let _ignored = self.consume_word("IN");
                let _ignored = self.consume_word("ORDER");
                duplicates_in_order = TruthValue::True;
            } else if self.consume_word("COLLATING") || self.at_word("SEQUENCE") {
                let _ignored = self.consume_word("SEQUENCE");
                let _ignored = self.consume_word("IS");
                collating_sequence = self.eat_word().map(|t| t.0);
            } else if self.consume_word("USING") {
                while !self.at_clause_boundary(&["GIVING", "OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    using_files.push(f);
                }
            } else if self.consume_word("INPUT") {
                let _ignored = self.consume_word("PROCEDURE");
                let _ignored = self.consume_word("IS");
                input_proc = Some(self.parse_proc_range()?);
            } else if self.consume_word("GIVING") {
                while !self.at_clause_boundary(&["OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    giving_files.push(f);
                }
            } else if self.consume_word("OUTPUT") {
                let _ignored = self.consume_word("PROCEDURE");
                let _ignored = self.consume_word("IS");
                output_proc = Some(self.parse_proc_range()?);
            } else {
                break;
            }
        }

        let is_file_sort = !using_files.is_empty()
            || input_proc.is_some()
            || !giving_files.is_empty()
            || output_proc.is_some();
        if is_file_sort {
            Ok(Stmt::SortFile {
                sd_file: first_ref.name.base,
                keys,
                duplicates_in_order,
                collating_sequence,
                using_files,
                input_proc,
                giving_files,
                output_proc,
                span: start.merge(self.current_span()),
            })
        } else {
            self.reject_in_pre_cobol2002("table SORT", start);
            Ok(Stmt::SortTable {
                table: first_ref,
                keys,
                duplicates_in_order,
                collating_sequence,
                span: start.merge(self.current_span()),
            })
        }
    }

    /// Parses `[ON] {ASCENDING | DESCENDING} [KEY] [IS] key ...` clauses for `SORT`/`MERGE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_sort_merge_keys(&mut self) -> Result<Vec<(KeyOrder, Vec<DataRef>)>> {
        let mut keys = Vec::new();
        loop {
            let _ignored = self.consume_word("ON");
            let order = if self.consume_word("ASCENDING") {
                KeyOrder::Ascending
            } else if self.consume_word("DESCENDING") {
                KeyOrder::Descending
            } else {
                break;
            };
            let _ignored = self.consume_word("KEY");
            let _ignored = self.consume_word("IS");
            let mut key_refs = Vec::new();
            while !self.at_clause_boundary(&[
                "ON",
                "ASCENDING",
                "DESCENDING",
                "WITH",
                "DUPLICATES",
                "COLLATING",
                "SEQUENCE",
                "USING",
                "INPUT",
                "GIVING",
                "OUTPUT",
            ]) {
                key_refs.push(self.parse_data_ref()?);
            }
            keys.push((order, key_refs));
        }
        Ok(keys)
    }

    /// Parses `START file [KEY IS rel_op key] [INVALID KEY ...] [END-START]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `START` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_start_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol74("START statement", start);
        self.advance();
        let file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_START_FILE")?
        };
        let mut position = StartPositionSpec::KeyRelation;
        let mut key_rel = None;
        let mut key_length = None;
        if self.consume_word("FIRST") {
            position = StartPositionSpec::First;
        } else if self.consume_word("LAST") {
            position = StartPositionSpec::Last;
        } else if self.consume_word("KEY") {
            let _ignored = self.consume_word("IS");
            if self.consume_word("FIRST") {
                position = StartPositionSpec::First;
            } else if self.consume_word("LAST") {
                position = StartPositionSpec::Last;
            } else {
                let neg = self.consume_word("NOT");
                let base_op = self
                    .try_eat_rel_op_without_not()
                    .unwrap_or(crate::ast::proc_div::RelOp::Eq);
                let op = if neg {
                    match base_op {
                        crate::ast::proc_div::RelOp::Lt => crate::ast::proc_div::RelOp::Ge,
                        crate::ast::proc_div::RelOp::Gt => crate::ast::proc_div::RelOp::Le,
                        _ => crate::ast::proc_div::RelOp::Ne,
                    }
                } else {
                    base_op
                };
                let k = self.parse_data_ref()?;
                key_rel = Some((op, k));
            }
        }
        let _ignored = self.consume_word("WITH");
        if self.consume_any_word(&["SIZE", "LENGTH"]) {
            let _ignored = self.consume_word("IS");
            key_length = Some(self.parse_expr()?);
        }
        let handlers = self.parse_invalid_key_or_exception_handlers("END-START")?;
        let _ignored = self.consume_scope_terminator("END-START");
        Ok(Stmt::Start {
            file,
            key_rel,
            position,
            key_length,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `STOP {RUN [[WITH] {NORMAL | ERROR} [STATUS] [expr] | RETURNING expr] | literal}`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STOP` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_stop_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        if self.consume_word("ERROR") {
            return self.build_stop_error_stmt(start);
        }
        if self.at_word("THREAD") {
            return Ok(self.parse_stop_thread_stmt(start));
        }
        let kind = if self.consume_word("RUN") {
            let status = if self.consume_any_word(&["RETURNING", "GIVING"]) {
                Some(self.parse_expr()?)
            } else if self.consume_word("WITH")
                || matches!(self.current_word(), Some("ERROR" | "NORMAL"))
            {
                let is_err = self.consume_word("ERROR");
                if !is_err {
                    let _ignored = self.consume_word("NORMAL");
                }
                let _ignored = self.consume_word("STATUS");
                if self.at_clause_boundary(&[]) {
                    let code_sym = self.interner.intern(if is_err { "1" } else { "0" })?;
                    Some(Expr::Literal {
                        atom: crate::ast::data_div::ValueAtom::Integer(code_sym),
                        span: start,
                    })
                } else {
                    Some(self.parse_expr()?)
                }
            } else if !self.at_clause_boundary(&[]) {
                if let Some(sec_sym) = self.section_header_sym() {
                    let sec_sp = self.current_span();
                    let sec_orig = self
                        .interner
                        .resolve_original(sec_sym)
                        .unwrap_or("?")
                        .to_owned();
                    let kw_sp = self.peek_non_sep_at(1).map_or(sec_sp, |t| t.span);
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0004UndefinedSymbol,
                        Some(sec_sp),
                        format!("'{sec_orig}' is not defined"),
                    ));
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected SECTION");
                    None
                } else {
                    Some(self.parse_expr()?)
                }
            } else {
                None
            };
            if status.is_some() {
                self.reject_in_pre_cobol2002("STOP RUN RETURNING / WITH STATUS", start);
            }
            StopKind::Run(status)
        } else {
            let expr = self.parse_expr()?;
            let next_tok_span = self.current_span();
            StopKind::Literal {
                expr,
                next_tok_span,
            }
        };
        Ok(Stmt::Stop {
            kind,
            span: start.merge(self.current_span()),
        })
    }

    /// Desugars `STOP ERROR` into `DISPLAY "libcob: " FUNCTION TRIM(FUNCTION MODULE-SOURCE) ":<line>: error: STOP ERROR" UPON SYSERR` + `STOP RUN 1`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STOP` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn build_stop_error_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let span = start.merge(self.current_span());
        let line_no = self.line_no_for_span(start);
        let mod_src_sym = self.interner.intern("MODULE-SOURCE")?;
        let trim_sym = self.interner.intern("TRIM")?;
        let syserr_sym = self.interner.intern("SYSERR")?;
        let one_sym = self.interner.intern("1")?;
        let mod_src_call = Expr::FunctionCall {
            name: mod_src_sym,
            syntax: crate::ast::proc_div::FunctionCallSyntax::ExplicitKeyword,
            args: Vec::new(),
            refmod: None,
            span,
        };
        let trimmed_src = Expr::FunctionCall {
            name: trim_sym,
            syntax: crate::ast::proc_div::FunctionCallSyntax::ExplicitKeyword,
            args: vec![crate::ast::proc_div::SubscriptItem::Expr(mod_src_call)],
            refmod: None,
            span,
        };
        let prefix_lit = Expr::Literal {
            atom: crate::ast::data_div::ValueAtom::String {
                bytes: Vec::from(b"libcob: ".as_slice()),
                prefix: crate::token::StringPrefix::Plain,
            },
            span,
        };
        let suffix_lit = Expr::Literal {
            atom: crate::ast::data_div::ValueAtom::String {
                bytes: format!(":{line_no}: error: STOP ERROR").into_bytes(),
                prefix: crate::token::StringPrefix::Plain,
            },
            span,
        };
        let disp = Stmt::Display {
            operands: vec![prefix_lit, trimmed_src, suffix_lit],
            upon: Some(syserr_sym),
            advancing: crate::ast::proc_div::DisplayAdvancing::AdvanceLine,
            screen_ext: None,
            handlers: EventHandlers::default(),
            span,
        };
        let stop = Stmt::Stop {
            kind: StopKind::Run(Some(Expr::Literal {
                atom: crate::ast::data_div::ValueAtom::Integer(one_sym),
                span,
            })),
            span,
        };
        Ok(Stmt::If {
            condition: crate::ast::proc_div::Condition::BooleanConst {
                value: TruthValue::True,
                span,
            },
            then_body: vec![disp, stop],
            else_body: Vec::new(),
            span,
        })
    }
}
