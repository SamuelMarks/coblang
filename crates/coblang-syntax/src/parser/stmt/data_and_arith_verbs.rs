//! Cohesive `data_and_arith_verbs` submodule for `stmt`.

use super::console_markup_oo_verbs::orient_inspect_qualifier;
use crate::ast::proc_div::DataRef;
use crate::ast::proc_div::{
    BoundSide, CorrespondingMode, Expr, FileRetryPhrase, InitializeFillerMode, InitializeValueMode,
    InspectBound, InspectOperation, InspectQualifier, JsonDetailPresence, OpenMode, OpenOptionSpec,
    PassingMode, Stmt,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};

impl Parser<'_> {
    /// Parses `FREE target ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `FREE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_free_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::AllocateStatement,
            "FREE",
            start,
        );
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            targets.push(self.parse_data_ref()?);
        }
        Ok(Stmt::Free {
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `GENERATE report-or-group`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `GENERATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_generate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReportWriter,
            "GENERATE",
            start,
        );
        self.advance();
        let target = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_GENERATE")?
        };
        Ok(Stmt::Generate {
            target,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `GO [TO] [proc ...] [DEPENDING [ON] expr]` or `GO [TO] ENTRY name ... [DEPENDING [ON] expr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `GO` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_goto_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let _ignored = self.consume_word("TO");
        if self.consume_word("ENTRY") {
            let mut targets = Vec::new();
            while !self.at_eof()
                && (matches!(self.peek().kind, TokenKind::StringLit { .. })
                    || !self.at_clause_boundary(&["DEPENDING"]))
            {
                let Some(pair) = self.eat_any_word_or_string_sym() else {
                    break;
                };
                targets.push(pair);
            }
            let depending_on = if self.consume_word("DEPENDING") {
                let _ignored = self.consume_word("ON");
                Some(self.parse_expr()?)
            } else {
                None
            };
            let diag_sp = self.current_span();
            self.emit_goto_entry_dialect_diag(diag_sp);
            return Ok(Stmt::GoToEntry {
                targets,
                depending_on,
                span: start.merge(diag_sp),
            });
        }
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&["DEPENDING"]) {
            targets.push(self.parse_qualified_name()?);
        }
        let depending_on = if self.consume_word("DEPENDING") {
            let _ignored = self.consume_word("ON");
            Some(self.parse_expr()?)
        } else {
            None
        };
        if targets.is_empty() && depending_on.is_none() {
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::GotoStatementWithoutName,
                "GO TO without procedure-name",
                start,
            );
        }
        Ok(Stmt::GoTo {
            targets,
            depending_on,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `GOBACK [RETURNING/GIVING expr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `GOBACK` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_goback_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol2002("GOBACK statement", start);
        self.advance();
        let has_status = if self.consume_any_word(&["RETURNING", "GIVING"]) {
            true
        } else if self.consume_word("WITH") {
            let _ignored = self.consume_any_word(&["NORMAL", "ERROR"]);
            let _ignored = self.consume_word("STATUS");
            true
        } else {
            false
        };
        let returning = if has_status && !self.at_clause_boundary(&[]) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Stmt::Goback {
            returning,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `IF cond [THEN] ... [ELSE ...] [END-IF]` (binding `ELSE` to innermost open `IF`!).
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `IF` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_if_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let errs_before = self.sink.error_count();
        let condition = self.parse_condition()?;
        let had_cond_err = self.sink.error_count() > errs_before;
        let _ignored = self.consume_word("THEN");
        let pre85 = self.dialect.base_dialect.is_pre_cobol85();
        let stops: &[&str] = if pre85 {
            &["ELSE", "OTHERWISE", "END-IF"]
        } else {
            &["ELSE", "END-IF"]
        };
        let then_body = self.parse_stmt_block(stops)?;
        if then_body.is_empty() {
            if had_cond_err {
                self.emit_syntax_error(start, "IF without imperative statement");
            } else {
                self.emit_configured_missing_statement(start, "IF");
            }
        }
        let else_body = if self.consume_word("ELSE") || (pre85 && self.consume_word("OTHERWISE")) {
            self.parse_stmt_block(stops)?
        } else {
            Vec::new()
        };
        let _ignored = self.consume_scope_terminator("END-IF");
        Ok(Stmt::If {
            condition,
            then_body,
            else_body,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `INITIALIZE target ... [WITH FILLER] [ALL|cat TO VALUE] [REPLACING ...] [DEFAULT]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INITIALIZE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_initialize_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::InitializeStatement,
            "INITIALIZE",
            start,
        );
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[
            "WITH",
            "FILLER",
            "ALL",
            "THEN",
            "REPLACING",
            "DEFAULT",
            "TO",
            "VALUE",
        ]) && self.starts_init_category_to_value().is_none()
        {
            targets.push(self.parse_data_ref()?);
        }

        let mut filler = InitializeFillerMode::ExcludeFiller;
        let mut value_mode = InitializeValueMode::CategoryDefault;
        let mut replacing = Vec::new();

        while !self.at_clause_boundary(&[]) {
            let _ignored = self.consume_any_word(&["WITH", "THEN"]);
            if self.consume_word("FILLER") {
                filler = InitializeFillerMode::IncludeFiller;
            } else if self.consume_word("DEFAULT") {
                if matches!(
                    value_mode,
                    InitializeValueMode::DefinedValue
                        | InitializeValueMode::CategoryDefinedValue(_)
                ) {
                    value_mode = InitializeValueMode::DefinedValueThenDefault;
                }
            } else if let Some(cat_sym) = self.starts_init_category_to_value() {
                self.advance();
                let _ignored = self.consume_word("DATA");
                let _ignored = self.consume_word("TO");
                let _ignored = self.consume_word("VALUE");
                value_mode = InitializeValueMode::CategoryDefinedValue(cat_sym);
            } else if self.consume_any_word(&["ALL", "VALUE", "TO"]) {
                if self.consume_word("DEFAULT") {
                    if matches!(
                        value_mode,
                        InitializeValueMode::DefinedValue
                            | InitializeValueMode::CategoryDefinedValue(_)
                    ) {
                        value_mode = InitializeValueMode::DefinedValueThenDefault;
                    }
                } else {
                    let _ignored = self.consume_word("TO");
                    let _ignored = self.consume_word("VALUE");
                    value_mode = InitializeValueMode::DefinedValue;
                }
            } else if self.consume_word("REPLACING") {
                while !self.at_clause_boundary(&["WITH", "THEN", "DEFAULT"])
                    && let Some((cat_sym, _, _)) = self.eat_word()
                {
                    let _ignored = self.consume_word("DATA");
                    let _ignored = self.consume_word("BY");
                    let rep = self.parse_expr()?;
                    replacing.push((cat_sym, rep));
                }
            } else {
                break;
            }
        }

        if filler == InitializeFillerMode::IncludeFiller
            || value_mode != InitializeValueMode::CategoryDefault
        {
            self.reject_in_pre_cobol2002("INITIALIZE WITH FILLER / TO VALUE / DEFAULT", start);
        }

        Ok(Stmt::Initialize {
            targets,
            filler,
            value_mode,
            replacing,
            span: start.merge(self.current_span()),
        })
    }

    /// Returns `Some(sym)` when the upcoming tokens form `<init-category> [DATA] TO [VALUE]`.
    #[must_use]
    pub(super) fn starts_init_category_to_value(&self) -> Option<coblang_common::SymbolId> {
        let TokenKind::Word { sym, .. } = self.peek().kind else {
            return None;
        };
        let is_cat = matches!(
            self.kw_str(sym),
            "ALPHABETIC"
                | "ALPHANUMERIC"
                | "ALPHANUMERIC-EDITED"
                | "NUMERIC"
                | "NUMERIC-EDITED"
                | "NATIONAL"
                | "NATIONAL-EDITED"
                | "UTF-8"
                | "BOOLEAN"
                | "BIT"
                | "DATA-POINTER"
                | "PROGRAM-POINTER"
                | "FUNCTION-POINTER"
                | "OBJECT-REFERENCE"
        );
        if is_cat
            && (self.peek_word_at(1, "TO")
                || (self.peek_word_at(1, "DATA") && self.peek_word_at(2, "TO")))
        {
            Some(sym)
        } else {
            None
        }
    }

    /// Parses `INITIATE report ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INITIATE` verb.
    pub(super) fn parse_initiate_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReportWriter,
            "INITIATE",
            start,
        );
        self.advance();
        let mut reports = Vec::new();
        while !self.at_clause_boundary(&[])
            && let Some((r, _, _)) = self.eat_word()
        {
            reports.push(r);
        }
        Stmt::Initiate {
            reports,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `INSPECT target TALLYING / REPLACING / CONVERTING ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INSPECT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_inspect_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        use crate::parser::stmt_diag::InspectScanDir;

        self.check_era_feature(
            coblang_diag::FeatureRuleKey::InspectStatement,
            "INSPECT",
            start,
        );
        self.advance();
        let mut scan_dir = if self.consume_word("BACKWARD") {
            InspectScanDir::Backward
        } else {
            InspectScanDir::Forward
        };
        let target = self.parse_expr()?;
        if self.consume_word("BACKWARD") {
            scan_dir = InspectScanDir::Backward;
        }
        let mut operations = Vec::new();

        while !self.at_end_or_period() {
            if self.consume_word("TALLYING") {
                self.parse_inspect_tallying_clauses(scan_dir, &mut operations)?;
            } else if self.consume_word("REPLACING") {
                while let Some(raw_qual) = self.try_eat_inspect_qualifier() {
                    let qual = orient_inspect_qualifier(raw_qual, scan_dir);
                    if qual == InspectQualifier::Characters {
                        let _ignored = self.consume_word("BY");
                        let by = self.parse_expr()?;
                        let bounds = self.parse_inspect_bounds()?;
                        operations.push(InspectOperation::Replacing {
                            qualifier: qual,
                            pattern: None,
                            by,
                            bounds,
                        });
                    } else {
                        loop {
                            let pattern = Some(self.parse_expr()?);
                            let _ignored = self.consume_word("BY");
                            let by = self.parse_expr()?;
                            let bounds = self.parse_inspect_bounds()?;
                            operations.push(InspectOperation::Replacing {
                                qualifier: qual,
                                pattern,
                                by,
                                bounds,
                            });
                            if self.at_clause_boundary(&[
                                "CHARACTERS",
                                "ALL",
                                "LEADING",
                                "FIRST",
                                "TRAILING",
                                "TALLYING",
                                "REPLACING",
                                "CONVERTING",
                            ]) {
                                break;
                            }
                        }
                    }
                }
            } else if self.at_word("CONVERTING") {
                let conv_sp = self.current_span();
                self.advance();
                self.reject_in_pre_cobol85("INSPECT CONVERTING", conv_sp);
                let from = self.parse_expr()?;
                let _ignored = self.consume_word("TO");
                let to = self.parse_expr()?;
                let bounds = self.parse_inspect_bounds()?;
                operations.push(InspectOperation::Converting { from, to, bounds });
            } else {
                break;
            }
        }

        Ok(Stmt::Inspect {
            target,
            operations,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses one or more `counter FOR {CHARACTERS | {ALL|LEADING|FIRST|TRAILING} pat ...}` clauses in `INSPECT TALLYING`.
    ///
    /// # Arguments
    ///
    /// * `scan_dir` - Forward or `BACKWARD` scan orientation.
    /// * `operations` - Output [`InspectOperation`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_inspect_tallying_clauses(
        &mut self,
        scan_dir: crate::parser::stmt_diag::InspectScanDir,
        operations: &mut Vec<InspectOperation>,
    ) -> Result<()> {
        while !self.at_clause_boundary(&["REPLACING", "CONVERTING"]) {
            let counter = self.parse_data_ref()?;
            let had_for = self.consume_word("FOR");
            let before_len = operations.len();
            self.parse_inspect_tallying_qualifiers(&counter, scan_dir, operations)?;
            if operations.len() == before_len {
                self.emit_syntax_error(self.current_span(), "TALLYING clause is incomplete");
                if had_for && !self.at_clause_boundary(&["REPLACING", "CONVERTING"]) {
                    while !self.at_clause_boundary(&["FOR", "REPLACING", "CONVERTING"]) {
                        self.advance();
                    }
                    if self.consume_word("FOR") {
                        self.emit_syntax_error(
                            self.current_span(),
                            "missing CHARACTERS/ALL/LEADING/TRAILING phrase after FOR phrase",
                        );
                        self.parse_inspect_tallying_qualifiers(&counter, scan_dir, operations)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Parses qualified `TALLYING` phrases for `counter`.
    ///
    /// # Arguments
    ///
    /// * `counter` - Target tallying counter [`DataRef`].
    /// * `scan_dir` - Forward or `BACKWARD` scan orientation.
    /// * `operations` - Output [`InspectOperation`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_inspect_tallying_qualifiers(
        &mut self,
        counter: &DataRef,
        scan_dir: crate::parser::stmt_diag::InspectScanDir,
        operations: &mut Vec<InspectOperation>,
    ) -> Result<()> {
        while let Some(raw_qual) = self.try_eat_inspect_qualifier() {
            let qual = orient_inspect_qualifier(raw_qual, scan_dir);
            if qual == InspectQualifier::Characters {
                let bounds = self.parse_inspect_bounds()?;
                operations.push(InspectOperation::Tallying {
                    counter: counter.clone(),
                    qualifier: qual,
                    pattern: None,
                    bounds,
                });
                continue;
            }
            loop {
                let pattern = if matches!(
                    self.current_word(),
                    Some("ALL" | "LEADING" | "TRAILING" | "FIRST")
                ) {
                    self.emit_syntax_error(
                        self.current_span(),
                        "missing value between ALL/LEADING/TRAILING words",
                    );
                    None
                } else if self.at_clause_boundary(&[
                    "REPLACING",
                    "CONVERTING",
                    "TALLYING",
                    "CHARACTERS",
                ]) {
                    self.emit_syntax_error(self.current_span(), "TALLYING clause is incomplete");
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                let bounds = self.parse_inspect_bounds()?;
                let stopped = pattern.is_none();
                operations.push(InspectOperation::Tallying {
                    counter: counter.clone(),
                    qualifier: qual,
                    pattern,
                    bounds,
                });
                if stopped
                    || self.at_clause_boundary(&[
                        "CHARACTERS",
                        "ALL",
                        "LEADING",
                        "FIRST",
                        "TRAILING",
                        "TALLYING",
                        "REPLACING",
                        "CONVERTING",
                        "FOR",
                    ])
                    || self.starts_next_tallying_counter_for()
                {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Returns `true` when the upcoming tokens form `<data-ref> FOR` (starting a new `TALLYING` counter).
    #[must_use]
    pub(super) fn starts_next_tallying_counter_for(&self) -> bool {
        if !self
            .peek_non_sep_at(0)
            .is_some_and(|first| matches!(first.kind, TokenKind::Word { .. }))
        {
            return false;
        }
        let mut off = 1;
        while matches!(self.peek_word_str_at(off), Some("IN" | "OF")) {
            off += 2;
        }
        while let Some(tok) = self.peek_non_sep_at(off) {
            if tok.kind != TokenKind::LParen {
                break;
            }
            let mut depth = 1_u32;
            off += 1;
            while depth > 0 {
                let Some(inner) = self.peek_non_sep_at(off) else {
                    return false;
                };
                match inner.kind {
                    TokenKind::LParen => depth += 1,
                    TokenKind::RParen => depth -= 1,
                    TokenKind::Eof => return false,
                    _ => {}
                }
                off += 1;
            }
        }
        self.peek_word_str_at(off) == Some("FOR")
    }

    /// Consumes `CHARACTERS`, `ALL`, `LEADING`, `FIRST`, or `TRAILING` in `INSPECT`.
    pub(super) fn try_eat_inspect_qualifier(&mut self) -> Option<InspectQualifier> {
        if self.consume_word("CHARACTERS") {
            Some(InspectQualifier::Characters)
        } else if self.consume_word("ALL") {
            Some(InspectQualifier::All)
        } else if self.consume_word("LEADING") {
            Some(InspectQualifier::Leading)
        } else if self.consume_word("FIRST") {
            Some(InspectQualifier::First)
        } else if self.consume_word("TRAILING") {
            Some(InspectQualifier::Trailing)
        } else {
            None
        }
    }

    /// Parses zero or more `[BEFORE|AFTER [INITIAL] expr]` window clauses in `INSPECT`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_inspect_bounds(&mut self) -> Result<Vec<InspectBound>> {
        use crate::parser::stmt_diag::InspectBoundsSeen;

        let mut bounds = Vec::new();
        let mut seen = InspectBoundsSeen::Neither;
        while matches!(self.current_word(), Some("BEFORE" | "AFTER")) {
            let kw_sp = self.current_span();
            let side = if self.consume_word("BEFORE") {
                if seen.mark_before() {
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected BEFORE");
                }
                BoundSide::Before
            } else {
                let _ignored = self.consume_word("AFTER");
                if seen.mark_after() {
                    self.emit_syntax_error(kw_sp, "syntax error, unexpected AFTER");
                }
                BoundSide::After
            };
            let _ignored = self.consume_word("INITIAL");
            let pattern = self.parse_expr()?;
            bounds.push(InspectBound { side, pattern });
        }
        Ok(bounds)
    }

    /// Parses `INVOKE receiver method [USING ...] [RETURNING ...] [END-INVOKE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `INVOKE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_invoke_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::OoCobol, "INVOKE", start);
        self.advance();
        let receiver = self.parse_expr()?;
        let method = self.parse_expr()?;
        let mut args = Vec::new();
        if self.consume_word("USING") {
            let mut mode = PassingMode::ByReference;
            while !self.at_call_arg_boundary(&["RETURNING", "END-INVOKE"]) {
                let arg = self.parse_single_call_arg(mode)?;
                if let crate::ast::proc_div::CallArg::Value { mode: m, .. } = &arg {
                    mode = *m;
                }
                args.push(arg);
            }
        }
        let returning = if self.consume_word("RETURNING") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let _ignored = self.consume_word("END-INVOKE");
        Ok(Stmt::Invoke {
            receiver,
            method,
            args,
            returning,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `JSON GENERATE ...` or `JSON PARSE ... [END-JSON]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `JSON` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_json_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::JsonStatement, "JSON", start);
        self.advance();
        if self.consume_word("GENERATE") {
            let destination = self.parse_data_ref()?;
            let _ignored = self.consume_word("FROM");
            let source = self.parse_markup_source_ref()?;
            let mut count_in = None;
            let mut name_mappings = Vec::new();
            let mut suppress_clauses = Vec::new();
            let mut converting_clauses = Vec::new();
            let stop = &[
                "COUNT",
                "NAME",
                "SUPPRESS",
                "CONVERTING",
                "ON",
                "EXCEPTION",
                "NOT",
                "END-JSON",
            ];
            while !self.at_markup_boundary(&["ON", "EXCEPTION", "NOT", "END-JSON"]) {
                if self.consume_word("COUNT") {
                    let _ignored = self.consume_word("IN");
                    count_in = Some(self.parse_data_ref()?);
                } else if self.consume_word("NAME") {
                    let _ignored = self.consume_word("OF");
                    self.parse_markup_name_clauses(stop, &mut name_mappings)?;
                } else if self.consume_word("SUPPRESS") {
                    self.parse_markup_suppress_clauses(stop, &mut suppress_clauses)?;
                } else if self.consume_word("CONVERTING") {
                    self.parse_json_converting_clauses(stop, &mut converting_clauses)?;
                } else {
                    self.advance();
                }
            }
            let handlers = self.parse_event_handlers("EXCEPTION", "END-JSON")?;
            let _ignored = self.consume_word("END-JSON");
            Ok(Stmt::JsonGenerate {
                destination,
                source,
                count_in,
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: start.merge(self.current_span()),
            })
        } else {
            let _ignored = self.consume_word("PARSE");
            let source = self.parse_expr()?;
            let _ignored = self.consume_word("INTO");
            let destination = self.parse_data_ref()?;
            let mut detail = JsonDetailPresence::Standard;
            let mut name_mappings = Vec::new();
            let mut suppress_clauses = Vec::new();
            let mut converting_clauses = Vec::new();
            let stop = &[
                "WITH",
                "DETAIL",
                "NAME",
                "SUPPRESS",
                "CONVERTING",
                "ON",
                "EXCEPTION",
                "NOT",
                "END-JSON",
            ];
            while !self.at_markup_boundary(&["ON", "EXCEPTION", "NOT", "END-JSON"]) {
                if self.consume_word("WITH") {
                    if self.consume_word("DETAIL") {
                        detail = JsonDetailPresence::WithDetail;
                    }
                } else if self.consume_word("DETAIL") {
                    detail = JsonDetailPresence::WithDetail;
                } else if self.consume_word("NAME") {
                    let _ignored = self.consume_word("OF");
                    self.parse_markup_name_clauses(stop, &mut name_mappings)?;
                } else if self.consume_word("SUPPRESS") {
                    self.parse_markup_suppress_clauses(stop, &mut suppress_clauses)?;
                } else if self.consume_word("CONVERTING") {
                    self.parse_json_converting_clauses(stop, &mut converting_clauses)?;
                } else {
                    self.advance();
                }
            }
            let handlers = self.parse_event_handlers("EXCEPTION", "END-JSON")?;
            let _ignored = self.consume_word("END-JSON");
            Ok(Stmt::JsonParse {
                source,
                destination,
                detail,
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: start.merge(self.current_span()),
            })
        }
    }

    /// Parses a CODASYL `NOTE` commentary sentence, consuming tokens until `.` or sentence boundary.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `NOTE` verb.
    pub(super) fn parse_note_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.check_era_feature(coblang_diag::FeatureRuleKey::NoteStatement, "NOTE", start);
        self.advance();
        while !self.at_period() && !self.at_sentence_boundary() {
            self.advance();
        }
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `MERGE sd-file ON KEY ... USING ... {GIVING ... | OUTPUT PROCEDURE ...}`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `MERGE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_merge_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(coblang_diag::FeatureRuleKey::MergeStatement, "MERGE", start);
        self.advance();
        let sd_file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_MERGE")?
        };
        let keys = self.parse_sort_merge_keys()?;
        let mut collating_sequence = None;
        let mut using_files = Vec::new();
        let mut giving_files = Vec::new();
        let mut output_proc = None;

        while !self.at_clause_boundary(&[]) {
            if self.consume_word("COLLATING") || self.at_word("SEQUENCE") {
                let _ignored = self.consume_word("SEQUENCE");
                let _ignored = self.consume_word("IS");
                collating_sequence = self.eat_word().map(|t| t.0);
            } else if self.consume_word("USING") {
                while !self.at_clause_boundary(&["GIVING", "OUTPUT"])
                    && let Some((f, _, _)) = self.eat_word()
                {
                    using_files.push(f);
                }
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

        Ok(Stmt::Merge {
            sd_file,
            keys,
            collating_sequence,
            using_files,
            giving_files,
            output_proc,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `MOVE [CORRESPONDING|CORR] src TO dst ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `MOVE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_move_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mode = if self.consume_any_word(&["CORRESPONDING", "CORR"]) {
            CorrespondingMode::Corresponding
        } else {
            CorrespondingMode::Standard
        };
        let source = self.parse_expr()?;
        if !self.consume_word("TO") {
            self.emit_syntax_error(self.current_span(), "expected `TO` in MOVE statement");
        }
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            if !targets.is_empty()
                && let Some(sec_sym) = self.section_header_sym()
            {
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
                break;
            }
            if matches!(
                self.peek().kind,
                TokenKind::StringLit { .. }
                    | TokenKind::IntegerLit(_)
                    | TokenKind::DecimalLit { .. }
                    | TokenKind::FloatLit(_)
            ) {
                self.emit_syntax_error(
                    start,
                    "invalid `MOVE` target: literal is not a receiving item",
                );
                self.advance();
                continue;
            }
            let dref = self.parse_data_ref()?;
            if targets.is_empty() && self.peek().kind == TokenKind::DoubleColon {
                self.advance();
                if let Some((prop_sym, prop_sp)) = self.eat_any_word_or_string_sym() {
                    let prop_orig = self
                        .interner
                        .resolve_original(prop_sym)
                        .unwrap_or("PROP")
                        .to_owned();
                    let tag = format!("__PROP_SET__:{prop_orig}");
                    let m_expr = Expr::Literal {
                        atom: crate::ast::data_div::ValueAtom::String {
                            bytes: tag.into_bytes(),
                            prefix: crate::token::StringPrefix::Plain,
                        },
                        span: prop_sp,
                    };
                    return Ok(Stmt::Invoke {
                        receiver: Expr::Data(dref),
                        method: m_expr,
                        args: vec![crate::ast::CallArg::Value {
                            mode: PassingMode::ByContent,
                            expr: source,
                        }],
                        returning: None,
                        span: start.merge(prop_sp),
                    });
                }
            }
            targets.push(dref);
        }
        Ok(Stmt::Move {
            mode,
            source,
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `MULTIPLY a BY b ... [GIVING dst ...] [ON SIZE ERROR ...] [END-MULTIPLY]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `MULTIPLY` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_multiply_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let lhs = self.parse_expr()?;
        if !self.consume_word("BY") {
            self.emit_syntax_error(self.current_span(), "expected `BY` in MULTIPLY statement");
        }
        let mut rhs = None;
        let mut by_targets = Vec::new();
        if self.lookahead_has_giving_before_end() {
            rhs = Some(self.parse_expr()?);
        } else {
            by_targets = self.parse_rounded_targets(&["GIVING", "SIZE", "END-MULTIPLY"])?;
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["SIZE", "END-MULTIPLY"])?
        } else {
            Vec::new()
        };
        let size_error = self.parse_size_error_handlers("END-MULTIPLY")?;
        let _ignored = self.consume_scope_terminator("END-MULTIPLY");
        Ok(Stmt::Multiply {
            lhs,
            rhs,
            by_targets,
            giving_targets,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `OPEN {INPUT | OUTPUT | I-O | EXTEND} file ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `OPEN` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_open_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut entries = Vec::new();
        let mut options = Vec::new();
        let mut retries = Vec::new();
        let mut mode = OpenMode::Input;
        let mut sticky_opt = OpenOptionSpec::Standard;
        let mut sticky_retry = FileRetryPhrase::None;
        while !self.at_clause_boundary(&[]) {
            if self.consume_word("EXCLUSIVE") {
                sticky_opt = OpenOptionSpec::SharingNoOther;
            } else if self.consume_word("SHARING") {
                sticky_opt = self.parse_sharing_phrase_option();
            } else if self.consume_word("RETRY") {
                sticky_retry =
                    self.parse_retry_phrase(&["INPUT", "OUTPUT", "I-O", "EXTEND", "SHARING"])?;
            } else if self.consume_word("INPUT") {
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Input;
            } else if self.consume_word("OUTPUT") {
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Output;
            } else if self.consume_word("I-O") {
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Io;
            } else if self.at_word("EXTEND") {
                let ext_sp = self.current_span();
                self.advance();
                if self.dialect.is_strict_standard_cobol()
                    && matches!(
                        self.dialect.base_dialect,
                        coblang_common::Dialect::Cobol60
                            | coblang_common::Dialect::Cobol61
                            | coblang_common::Dialect::Cobol61Extended
                            | coblang_common::Dialect::Cobol65
                            | coblang_common::Dialect::Cobol68
                    )
                {
                    self.sink.emit(coblang_diag::Diagnostic::error(
                        coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                        Some(ext_sp),
                        format!(
                            "OPEN EXTEND does not conform to {}",
                            self.dialect.base_dialect.display_label()
                        ),
                    ));
                }
                if !entries.is_empty() {
                    sticky_opt = OpenOptionSpec::Standard;
                    sticky_retry = FileRetryPhrase::None;
                }
                mode = OpenMode::Extend;
            } else if let Some((f, _, _)) = self.eat_word() {
                let (mut opt, mut entry_retry) = self.parse_open_entry_option()?;
                if sticky_opt != OpenOptionSpec::Standard && opt == OpenOptionSpec::Standard {
                    opt = sticky_opt;
                }
                if entry_retry == FileRetryPhrase::None && sticky_retry != FileRetryPhrase::None {
                    entry_retry = sticky_retry.clone();
                }
                entries.push((mode, f));
                options.push(opt);
                retries.push(entry_retry);
            } else {
                break;
            }
        }
        Ok(Stmt::Open {
            entries,
            options,
            retries,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `[WITH] {NO OTHER | READ ONLY | ALL OTHER}` immediately following `SHARING`.
    pub(super) fn parse_sharing_phrase_option(&mut self) -> OpenOptionSpec {
        let _ignored = self.consume_word("WITH");
        if self.consume_word("NO") {
            let _ignored = self.consume_word("OTHER");
            OpenOptionSpec::SharingNoOther
        } else if self.consume_word("READ") {
            let _ignored = self.consume_word("ONLY");
            OpenOptionSpec::SharingReadOnly
        } else {
            let _ignored = self.consume_word("ALL");
            let _ignored = self.consume_word("OTHER");
            OpenOptionSpec::SharingAllOther
        }
    }

    /// Parses optional trailing `WITH NO REWIND` / `REVERSED` / `WITH LOCK` / `SHARING ...` / `RETRY ...` on one `OPEN` entry.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_open_entry_option(&mut self) -> Result<(OpenOptionSpec, FileRetryPhrase)> {
        let mut opt = OpenOptionSpec::Standard;
        let mut retry = FileRetryPhrase::None;
        loop {
            let opt_sp = self.current_span();
            if self.consume_word("REVERSED") {
                opt = OpenOptionSpec::Reversed;
            } else if self.consume_word("EXCLUSIVE") {
                opt = OpenOptionSpec::SharingNoOther;
            } else if self.consume_word("SHARING") {
                self.reject_in_pre_cobol2002("OPEN SHARING phrase", opt_sp);
                opt = self.parse_sharing_phrase_option();
            } else if self.consume_word("RETRY") {
                retry = self
                    .parse_retry_phrase(&["INPUT", "OUTPUT", "I-O", "EXTEND", "WITH", "SHARING"])?;
            } else if self.consume_word("ALLOWING") {
                if self.consume_word("NO") {
                    let _ignored = self.consume_any_word(&["OTHER", "OTHERS"]);
                    opt = OpenOptionSpec::SharingNoOther;
                } else if self.consume_word("READERS") {
                    opt = OpenOptionSpec::SharingReadOnly;
                } else if self.consume_any_word(&["UPDATERS", "WRITERS", "ALL"]) {
                    opt = OpenOptionSpec::SharingAllOther;
                }
            } else if self.consume_word_pair("FOR", "LOCK") || self.consume_word("LOCK") {
                opt = OpenOptionSpec::WithLock;
            } else if self.consume_word("BULK-ADDITION") {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unfinished,
                    Some(opt_sp),
                    String::from("WITH BULK-ADDITION is not implemented"),
                ));
            } else if self.consume_word("MASS-UPDATE") {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unfinished,
                    Some(opt_sp),
                    String::from("WITH MASS-UPDATE is not implemented"),
                ));
            } else if self.consume_any_word(&["LEAVE", "REREAD", "DISP"]) {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0002Obsolete,
                    coblang_diag::WarningGroup::Obsolete,
                    Some(opt_sp),
                    String::from("OPEN LEAVE/REREAD/DISP is obsolete in GnuCOBOL"),
                ));
            } else if self.consume_word("WITH") {
                let w_sp = self.current_span();
                if self.consume_word("LOCK") {
                    opt = OpenOptionSpec::WithLock;
                } else if self.consume_word("BULK-ADDITION") {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Unfinished,
                        Some(w_sp),
                        String::from("WITH BULK-ADDITION is not implemented"),
                    ));
                } else if self.consume_word("MASS-UPDATE") {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Unfinished,
                        Some(w_sp),
                        String::from("WITH MASS-UPDATE is not implemented"),
                    ));
                } else if self.consume_word("NO") {
                    if self.consume_word("REWIND") {
                        opt = OpenOptionSpec::WithNoRewind;
                    } else {
                        let _ignored = self.consume_word("OTHER");
                    }
                }
            } else if self.consume_word_pair("NO", "REWIND") {
                opt = OpenOptionSpec::WithNoRewind;
            } else {
                break;
            }
        }
        Ok((opt, retry))
    }
}
