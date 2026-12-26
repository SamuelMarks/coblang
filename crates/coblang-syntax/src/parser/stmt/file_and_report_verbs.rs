//! Cohesive `file_and_report_verbs` submodule for `stmt`.

use super::{is_block_terminator_word, is_verb_starter};
use crate::ast::proc_div::{
    BoundSide, CorrespondingMode, DuplicateMatchMode, EventHandlers, Expr, JsonBoolClause,
    MarkupNameClause, MarkupNameTarget, MarkupSuppressClause, MarkupSuppressCond,
    MarkupSuppressGenericKind, MarkupSuppressNodeKind, MarkupSuppressSubject, QualifiedName,
    RoundedTarget, RoundingSpec, Stmt, StringSourceGroup, TruthValue, UnstringDelimiter,
    UnstringTarget, WriteTargetMode, XmlAttrPresence, XmlDeclPresence, XmlNationalReturn,
    XmlNodeTypeClause, XmlTypeClause, XmlValidatingTargetKind,
};
use crate::ast::proc_div::{DataRef, DataRefModifier};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};

impl Parser<'_> {
    /// Parses `STRING src ... DELIMITED BY {SIZE|pat} ... INTO dst [WITH POINTER ptr] [ON OVERFLOW ...] [END-STRING]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STRING` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_string_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::StringStatement,
            "STRING",
            start,
        );
        self.advance();
        let errs_before = self.sink.error_count();
        let mut groups = Vec::new();
        while !self.at_end_or_period() && !self.at_word("INTO") && !self.at_word("END-STRING") {
            let mut sources = Vec::new();
            while !self.at_end_or_period()
                && !matches!(
                    self.current_word(),
                    Some("DELIMITED" | "INTO" | "END-STRING")
                )
            {
                sources.push(self.parse_expr()?);
            }
            let delim_sp = self.current_span();
            let had_delimited = self.consume_word("DELIMITED");
            let delimiter = if had_delimited {
                let _ignored = self.consume_word("BY");
                if self.consume_word("SIZE") {
                    None
                } else {
                    Some(self.parse_expr()?)
                }
            } else {
                None
            };
            if sources.is_empty() {
                let msg = if groups.is_empty() {
                    "syntax error, unexpected DELIMITED"
                } else {
                    "syntax error, unexpected DELIMITED, expecting INTO"
                };
                self.emit_syntax_error(delim_sp, msg);
                continue;
            }
            groups.push(StringSourceGroup { sources, delimiter });
        }
        let prior_err = if self.sink.error_count() > errs_before {
            crate::parser::stmt_diag::PriorErrorState::AlreadyErrored
        } else {
            crate::parser::stmt_diag::PriorErrorState::Clean
        };
        let into = self.parse_string_into_clause(start, prior_err)?;
        let _ignored = self.consume_word("WITH");
        let pointer = if self.consume_word("POINTER") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let handlers = self.parse_event_handlers("OVERFLOW", "END-STRING")?;
        let _ignored = self.consume_scope_terminator("END-STRING");
        for grp in &groups {
            if let Some((h_sym, h_sp)) = self.first_handle_in_exprs(&grp.sources) {
                self.emit_handle_not_allowed(h_sym, h_sp);
                return Ok(Stmt::Continue {
                    after_seconds: None,
                    span: start.merge(self.current_span()),
                });
            }
        }
        if let Some(h_sym) = self.handle_sym_in_dref(&into) {
            self.emit_handle_not_allowed(h_sym, into.span);
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        Ok(Stmt::StringVerb {
            groups,
            into,
            pointer,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the mandatory `INTO target` clause of `STRING` with recovery diagnostics.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `STRING` verb.
    /// * `prior_err` - Whether an earlier `DELIMITED` group already emitted a diagnostic.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_string_into_clause(
        &mut self,
        start: SourceSpan,
        prior_err: crate::parser::stmt_diag::PriorErrorState,
    ) -> Result<DataRef> {
        if self.consume_word("INTO") {
            if !self.at_clause_boundary(&["WITH", "POINTER", "ON", "OVERFLOW", "NOT", "END-STRING"])
            {
                return self.parse_data_ref();
            }
            self.emit_syntax_error(
                self.current_span(),
                "syntax error, unexpected END-STRING, expecting class-name or SELF or SUPER or Identifier",
            );
        } else if prior_err == crate::parser::stmt_diag::PriorErrorState::Clean {
            self.emit_syntax_error(
                self.current_span(),
                "syntax error, unexpected END-STRING, expecting INTO",
            );
        }
        let miss = self.interner.intern("__MISSING_STRING_INTO")?;
        Ok(DataRef {
            modifier: DataRefModifier::Plain,
            name: QualifiedName {
                base: miss,
                qualifiers: Vec::new(),
                span: start,
            },
            subscripts: Vec::new(),
            refmod: None,
            span: start,
        })
    }

    /// Parses `SUBTRACT [CORR] a ... FROM b ... [GIVING dst ...] [ON SIZE ERROR ...] [END-SUBTRACT]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `SUBTRACT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_subtract_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mode = if self.consume_any_word(&["CORRESPONDING", "CORR"]) {
            CorrespondingMode::Corresponding
        } else if self.consume_word("TABLE") {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(start),
                String::from("SUBTRACT TABLE is not implemented"),
            ));
            CorrespondingMode::Table
        } else {
            CorrespondingMode::Standard
        };
        let mut subtrahends = Vec::new();
        while !self.at_end_or_period() && !self.at_word("FROM") {
            subtrahends.push(self.parse_expr()?);
        }
        let _ignored = self.consume_word("FROM");
        let mut from_giving_minuend = None;
        let mut from_targets = Vec::new();
        if self.lookahead_has_giving_before_end() {
            from_giving_minuend = Some(self.parse_expr()?);
        } else {
            from_targets = self.parse_rounded_targets(&["GIVING", "SIZE", "END-SUBTRACT"])?;
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["SIZE", "END-SUBTRACT"])?
        } else {
            Vec::new()
        };
        let size_error = self.parse_size_error_handlers("END-SUBTRACT")?;
        let _ignored = self.consume_scope_terminator("END-SUBTRACT");
        Ok(Stmt::Subtract {
            mode,
            subtrahends,
            from_giving_minuend,
            from_targets,
            giving_targets,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `TERMINATE report ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `TERMINATE` verb.
    pub(super) fn parse_terminate_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReportWriter,
            "TERMINATE",
            start,
        );
        self.advance();
        let mut reports = Vec::new();
        while !self.at_clause_boundary(&[])
            && let Some((r, _, _)) = self.eat_word()
        {
            reports.push(r);
        }
        Stmt::Terminate {
            reports,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `TRANSFORM target [CHARACTERS] FROM from-alpha TO to-alpha`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `TRANSFORM` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_transform_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let bad_target = if self.at_word("FUNCTION")
            || matches!(
                self.peek().kind,
                TokenKind::Word { sym, .. }
                    if self.is_active_bare_function(sym)
                        && !self.peek_word_at(1, "IN")
                        && !self.peek_word_at(1, "OF")
            ) {
            let err_sp = self.current_span();
            let _ignored = self.parse_expr()?;
            Some((
                err_sp,
                "syntax error, unexpected intrinsic function name, expecting class-name or SELF or SUPER or Identifier",
            ))
        } else if matches!(
            self.peek().kind,
            TokenKind::StringLit { .. }
                | TokenKind::IntegerLit(_)
                | TokenKind::DecimalLit { .. }
                | TokenKind::FloatLit(_)
        ) {
            let err_sp = self.current_span();
            self.advance();
            Some((
                err_sp,
                "syntax error, unexpected Literal, expecting class-name or SELF or SUPER or Identifier",
            ))
        } else {
            None
        };
        if let Some((err_sp, msg)) = bad_target {
            self.emit_syntax_error(err_sp, msg);
            let _ignored = self.consume_word("CHARACTERS");
            let _ignored = self.consume_word("FROM");
            let _ignored = self.parse_expr()?;
            let _ignored = self.consume_word("TO");
            let _ignored = self.parse_expr()?;
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        let target = self.parse_data_ref()?;
        let _ignored = self.consume_word("CHARACTERS");
        let _ignored = self.consume_word("FROM");
        let from = self.parse_expr()?;
        let _ignored = self.consume_word("TO");
        let to = self.parse_expr()?;
        Ok(Stmt::Transform {
            target,
            from,
            to,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `UNLOCK file [RECORD | RECORDS]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `UNLOCK` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_unlock_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol2002("UNLOCK statement", start);
        self.advance();
        let file = if let Some((s, _, _)) = self.eat_word() {
            s
        } else {
            self.interner.intern("__MISSING_UNLOCK")?
        };
        let _ignored = self.consume_any_word(&["RECORD", "RECORDS"]);
        Ok(Stmt::Unlock {
            file,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `UNSTRING src [DELIMITED BY ...] INTO ... [WITH POINTER p] [TALLYING IN t] [ON OVERFLOW ...] [END-UNSTRING]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `UNSTRING` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_unstring_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::UnstringStatement,
            "UNSTRING",
            start,
        );
        self.advance();
        if self.at_word("DELIMITED") || self.at_word("INTO") {
            return self.recover_missing_unstring_source(start);
        }
        let src_expr = self.parse_expr()?;
        let (source, pre_move_expr) = self.materialize_unstring_source(src_expr)?;
        let mut delimiters = Vec::new();
        if self.consume_word("DELIMITED") {
            let _ignored = self.consume_word("BY");
            loop {
                let all_occurrences = if self.consume_word("ALL") {
                    DuplicateMatchMode::AllRepeated
                } else {
                    DuplicateMatchMode::Single
                };
                let pattern = self.parse_expr()?;
                delimiters.push(UnstringDelimiter {
                    all_occurrences,
                    pattern,
                });
                if !self.consume_word("OR") {
                    break;
                }
            }
        }
        let targets = self.parse_unstring_into_targets()?;
        let mut pointer = None;
        let mut tallying = None;
        loop {
            let _ignored = self.consume_word("WITH");
            if self.consume_word("POINTER") {
                pointer = Some(self.parse_data_ref()?);
            } else if self.consume_word("TALLYING") {
                let _ignored = self.consume_word("IN");
                tallying = Some(self.parse_data_ref()?);
            } else {
                break;
            }
        }
        let handlers = self.parse_event_handlers("OVERFLOW", "END-UNSTRING")?;
        let _ignored = self.consume_scope_terminator("END-UNSTRING");
        let end_span = start.merge(self.current_span());
        let unstr = Stmt::Unstring {
            source: source.clone(),
            delimiters,
            targets,
            pointer,
            tallying,
            handlers,
            span: end_span,
        };
        if let Some(expr) = pre_move_expr {
            let mv = Stmt::Move {
                mode: CorrespondingMode::Standard,
                source: expr,
                targets: vec![source],
                span: end_span,
            };
            Ok(Stmt::If {
                condition: crate::ast::proc_div::Condition::BooleanConst {
                    value: TruthValue::True,
                    span: end_span,
                },
                then_body: vec![mv, unstr],
                else_body: Vec::new(),
                span: end_span,
            })
        } else {
            Ok(unstr)
        }
    }

    /// Emits an error and returns a placeholder `Stmt::Unstring` when the source operand is omitted.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `UNSTRING` verb.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning errors.
    pub(super) fn recover_missing_unstring_source(&mut self, start: SourceSpan) -> Result<Stmt> {
        let kw = self.current_word().unwrap_or("DELIMITED");
        let kw_owned = String::from(kw);
        self.emit_syntax_error(
            self.current_span(),
            &format!("syntax error, unexpected {kw_owned}"),
        );
        self.skip_malformed_unstring_tail();
        let _ignored = self.consume_scope_terminator("END-UNSTRING");
        let miss = self.interner.intern("__MISSING_UNSTRING_SRC")?;
        Ok(Stmt::Unstring {
            source: DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: miss,
                    qualifiers: Vec::new(),
                    span: start,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: start,
            },
            delimiters: Vec::new(),
            targets: Vec::new(),
            pointer: None,
            tallying: None,
            handlers: EventHandlers::default(),
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the mandatory `INTO target [DELIMITER IN d] [COUNT IN c] ...` list of `UNSTRING`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_unstring_into_targets(&mut self) -> Result<Vec<UnstringTarget>> {
        let mut targets = Vec::new();
        if self.consume_word("INTO") {
            let stop = [
                "WITH",
                "POINTER",
                "TALLYING",
                "ON",
                "OVERFLOW",
                "NOT",
                "END-UNSTRING",
            ];
            if self.at_clause_boundary(&stop) {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected END-UNSTRING, expecting class-name or SELF or SUPER or Identifier",
                );
            }
            while !self.at_clause_boundary(&stop) {
                let into = self.parse_data_ref()?;
                let delimiter_in = if self.consume_word("DELIMITER") {
                    let _ignored = self.consume_word("IN");
                    Some(self.parse_data_ref()?)
                } else {
                    None
                };
                let count_in = if self.consume_word("COUNT") {
                    let _ignored = self.consume_word("IN");
                    Some(self.parse_data_ref()?)
                } else {
                    None
                };
                targets.push(UnstringTarget {
                    into,
                    delimiter_in,
                    count_in,
                });
            }
        } else {
            let bad_msg = if self.at_word("DELIMITED") {
                "syntax error, unexpected DELIMITED, expecting INTO"
            } else {
                "syntax error, unexpected Identifier, expecting INTO"
            };
            self.emit_syntax_error(self.current_span(), bad_msg);
            self.skip_malformed_unstring_tail();
        }
        Ok(targets)
    }

    /// Returns `(source_ref, optional_pre_move_expr)` for an `UNSTRING` source expression.
    ///
    /// # Arguments
    ///
    /// * `src_expr` - Parsed `UNSTRING` source expression.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn materialize_unstring_source(
        &mut self,
        src_expr: Expr,
    ) -> Result<(DataRef, Option<Expr>)> {
        if let Expr::Data(d) = src_expr {
            return Ok((d, None));
        }
        let span = src_expr.span();
        let idx = self.synth_ws_entries.len();
        let tmp_sym = self.interner.intern(&format!("__UNSTRING_SRC_{idx}"))?;
        let byte_len = self.estimate_expr_char_len(&src_expr).max(1);
        let pic_sym = self.interner.intern(&format!("X({byte_len})"))?;
        let (value_clause, pre_move) = if let Expr::Literal { atom, .. } = &src_expr {
            (
                Some(crate::ast::data_div::ValueClause {
                    values: vec![crate::ast::data_div::ValueRange {
                        low: atom.clone(),
                        high: None,
                        span,
                    }],
                    false_value: None,
                    span,
                }),
                None,
            )
        } else {
            (None, Some(src_expr))
        };
        self.synth_ws_entries.push(crate::ast::data_div::DataEntry {
            level: coblang_common::LevelNumber::Independent77,
            name: crate::ast::data_div::DataEntryName::Named(tmp_sym),
            redefines: None,
            renames: None,
            picture: Some((pic_sym, span)),
            usage: None,
            sign: None,
            occurs: None,
            sync: crate::ast::data_div::SyncAlignment::Unsynchronized,
            justified: crate::ast::data_div::JustificationMode::StandardLeft,
            blank_when_zero: crate::ast::data_div::BlankWhenZeroMode::Normal,
            value: value_clause,
            flags: crate::ast::data_div::StorageLinkageFlags::default(),
            clause_counts: crate::ast::data_div::DataClauseCounts::default(),
            span,
        });
        let tmp_ref = DataRef {
            modifier: DataRefModifier::Plain,
            name: QualifiedName {
                base: tmp_sym,
                qualifiers: Vec::new(),
                span,
            },
            subscripts: Vec::new(),
            refmod: None,
            span,
        };
        Ok((tmp_ref, pre_move))
    }

    /// Estimates the byte length of a string literal or string-returning intrinsic expression.
    ///
    /// # Arguments
    ///
    /// * `expr` - Source expression to measure.
    #[must_use]
    pub(super) fn estimate_expr_char_len(&self, expr: &Expr) -> u32 {
        match expr {
            Expr::Literal {
                atom: crate::ast::data_div::ValueAtom::String { bytes, .. },
                ..
            } => u32::try_from(bytes.len()).unwrap_or(1),
            Expr::Data(d) => {
                if let Some(rm) = &d.refmod
                    && let Some(Expr::Literal {
                        atom: crate::ast::data_div::ValueAtom::Integer(s),
                        ..
                    }) = rm.length.as_deref()
                    && let Ok(n) = self.sym_str(*s).parse::<u32>()
                {
                    return n;
                }
                self.data_item_sizes
                    .get(&d.name.base)
                    .copied()
                    .unwrap_or(256)
            }
            Expr::FunctionCall { args, .. } => args
                .first()
                .and_then(|a| {
                    if let crate::ast::proc_div::SubscriptItem::Expr(inner) = a {
                        Some(self.estimate_expr_char_len(inner))
                    } else {
                        None
                    }
                })
                .unwrap_or(256),
            Expr::Binary {
                op: crate::ast::proc_div::BinaryOp::Concat,
                lhs,
                rhs,
                ..
            } => self
                .estimate_expr_char_len(lhs)
                .saturating_add(self.estimate_expr_char_len(rhs)),
            _ => 256,
        }
    }

    /// Parses `VALIDATE target ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `VALIDATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_validate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ValidateStatement,
            "VALIDATE",
            start,
        );
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            targets.push(self.parse_data_ref()?);
        }
        Ok(Stmt::Validate {
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `WRITE record [FROM src] [{BEFORE|AFTER} ADVANCING ...] [AT EOP / INVALID KEY ...] [END-WRITE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `WRITE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_write_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let target_mode = if self.consume_word("FILE") {
            self.reject_in_pre_cobol2002("WRITE FILE", start);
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
        let mut advancing = None;
        while !self.at_clause_boundary(&["AT", "END-OF-PAGE", "EOP", "INVALID", "NOT", "END-WRITE"])
        {
            if matches!(self.current_word(), Some("BEFORE" | "AFTER")) {
                let side = if self.consume_word("BEFORE") {
                    BoundSide::Before
                } else {
                    let _ignored = self.consume_word("AFTER");
                    BoundSide::After
                };
                let _ignored = self.consume_word("ADVANCING");
                let amt = self.parse_expr()?;
                let _ignored = self.consume_any_word(&["LINE", "LINES"]);
                advancing = Some((side, amt));
            } else if self.consume_word("RETRY") {
                let _ignored = self.parse_retry_phrase(&[
                    "BEFORE",
                    "AFTER",
                    "WITH",
                    "NO",
                    "LOCK",
                    "AT",
                    "END-OF-PAGE",
                    "EOP",
                    "INVALID",
                    "NOT",
                    "END-WRITE",
                ])?;
            } else if self.consume_any_word(&["WITH", "NO", "LOCK"]) {
                // Consume WRITE locking options.
            } else {
                break;
            }
        }
        let (handler_kind, handlers) = self.parse_write_handlers()?;
        let _ignored = self.consume_scope_terminator("END-WRITE");
        Ok(Stmt::Write {
            record,
            target_mode,
            from,
            advancing,
            handler_kind,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `XML GENERATE ...` or `XML PARSE ... [END-XML]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `XML` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_xml_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol2002("XML statement", start);
        self.advance();
        if self.consume_word("GENERATE") {
            self.parse_xml_generate_stmt(start)
        } else {
            self.parse_xml_parse_stmt(start)
        }
    }

    /// Parses `XML GENERATE` clauses following the `GENERATE` keyword.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `XML` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_xml_generate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let destination = self.parse_data_ref()?;
        let _ignored = self.consume_word("FROM");
        let source = self.parse_markup_source_ref()?;
        let mut count_in = None;
        let mut encoding = None;
        let mut xml_declaration = XmlDeclPresence::Omit;
        let mut attributes = XmlAttrPresence::ElementsOnly;
        let mut namespace = None;
        let mut namespace_prefix = None;
        let mut name_mappings = Vec::new();
        let mut type_mappings = Vec::new();
        let mut suppress_clauses = Vec::new();
        let stop = &[
            "COUNT",
            "WITH",
            "ENCODING",
            "XML-DECLARATION",
            "ATTRIBUTES",
            "NAMESPACE",
            "NAMESPACE-PREFIX",
            "NAME",
            "TYPE",
            "SUPPRESS",
            "ON",
            "EXCEPTION",
            "NOT",
            "END-XML",
        ];
        while !self.at_markup_boundary(&["ON", "EXCEPTION", "NOT", "END-XML"]) {
            if self.consume_word("WITH") {
                // Optional noise word preceding ENCODING / XML-DECLARATION / ATTRIBUTES.
            } else if self.consume_word("COUNT") {
                let _ignored = self.consume_word("IN");
                count_in = Some(self.parse_data_ref()?);
            } else if self.consume_word("ENCODING") {
                let _ignored = self.consume_word("IS");
                encoding = Some(Box::new(self.parse_expr()?));
            } else if self.consume_word("XML-DECLARATION") {
                xml_declaration = XmlDeclPresence::Include;
            } else if self.consume_word("ATTRIBUTES") {
                attributes = XmlAttrPresence::WithAttributes;
            } else if self.consume_word("NAMESPACE") {
                let _ignored = self.consume_word("IS");
                namespace = Some(Box::new(self.parse_expr()?));
            } else if self.consume_word("NAMESPACE-PREFIX") {
                let _ignored = self.consume_word("IS");
                namespace_prefix = Some(Box::new(self.parse_expr()?));
            } else if self.consume_word("NAME") {
                let _ignored = self.consume_word("OF");
                self.parse_markup_name_clauses(stop, &mut name_mappings)?;
            } else if self.consume_word("TYPE") {
                let _ignored = self.consume_word("OF");
                self.parse_xml_type_clauses(stop, &mut type_mappings)?;
            } else if self.consume_word("SUPPRESS") {
                self.parse_markup_suppress_clauses(stop, &mut suppress_clauses)?;
            } else {
                self.advance();
            }
        }
        let handlers = self.parse_event_handlers("EXCEPTION", "END-XML")?;
        let _ignored = self.consume_word("END-XML");
        let end_span = self.current_span();
        Ok(Stmt::XmlGenerate {
            destination,
            source,
            count_in,
            encoding,
            xml_declaration,
            attributes,
            namespace,
            namespace_prefix,
            name_mappings,
            type_mappings,
            suppress_clauses,
            handlers,
            end_span,
            span: start.merge(end_span),
        })
    }

    /// Parses `XML PARSE` clauses following the `XML` keyword.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `XML` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_xml_parse_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let _ignored = self.consume_word("PARSE");
        let source = self.parse_expr()?;
        let mut encoding = None;
        let mut returning_national = XmlNationalReturn::Alphanumeric;
        let mut validating = None;
        let mut validating_kind = XmlValidatingTargetKind::BufferOrMnemonic;
        while !self.at_clause_boundary(&["ON", "EXCEPTION", "NOT", "END-XML"]) {
            if self.consume_word("PROCESSING") {
                let _ignored = self.consume_word("PROCEDURE");
                break;
            } else if self.consume_word("PROCEDURE") {
                break;
            } else if self.consume_word("WITH") {
                // Optional noise word preceding ENCODING / VALIDATING.
            } else if self.consume_word("ENCODING") {
                let _ignored = self.consume_word("IS");
                encoding = Some(self.parse_expr()?);
            } else if self.consume_word("RETURNING") {
                if self.consume_word("NATIONAL") {
                    returning_national = XmlNationalReturn::National;
                }
            } else if self.consume_word("VALIDATING") {
                let _ignored = self.consume_word("WITH");
                validating_kind = if self.consume_word("FILE") {
                    XmlValidatingTargetKind::ExplicitFile
                } else {
                    XmlValidatingTargetKind::BufferOrMnemonic
                };
                validating = Some(self.parse_expr()?);
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_word("IS");
        let processing_proc = self.parse_proc_range()?;
        let handlers = self.parse_event_handlers("EXCEPTION", "END-XML")?;
        let _ignored = self.consume_word("END-XML");
        Ok(Stmt::XmlParse {
            source,
            encoding,
            returning_national,
            validating,
            validating_kind,
            processing_proc,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses the `FROM` record data reference of `XML GENERATE` / `JSON GENERATE`, rejecting `FUNCTION`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_markup_source_ref(&mut self) -> Result<DataRef> {
        if self.at_word("FUNCTION") {
            let err_sp = self.current_span();
            self.emit_syntax_error(err_sp, "unexpected intrinsic function name");
            let _ignored = self.parse_expr()?;
            let sym = self.interner.intern("__INVALID_MARKUP_SRC")?;
            return Ok(DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: sym,
                    qualifiers: Vec::new(),
                    span: err_sp,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: err_sp,
            });
        }
        self.parse_data_ref()
    }

    /// Returns `true` when at sentence end, `stop_words`, or a statement/block boundary other than `SUPPRESS`/`WHEN`/`TYPE`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause-stopping keywords recognized at the current markup nesting level.
    pub(super) fn at_markup_boundary(&mut self, stop_words: &[&str]) -> bool {
        self.skip_separators();
        if self.at_end_or_period() {
            return true;
        }
        if let Some(w) = self.current_word() {
            if stop_words.contains(&w) {
                return true;
            }
            if matches!(w, "SUPPRESS" | "WHEN" | "TYPE") {
                return false;
            }
            return is_verb_starter(Some(w))
                || is_block_terminator_word(w)
                || self.at_paragraph_header()
                || self.at_section_header();
        }
        false
    }

    /// Parses one or more `item [IS] {literal | OMITTED}` entries inside `NAME [OF]`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`MarkupNameClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_markup_name_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<MarkupNameClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let target = self.parse_data_ref()?;
            let _ignored = self.consume_word("IS");
            let (override_name, end_sp) = if self.consume_word("OMITTED") {
                (MarkupNameTarget::Omitted, self.current_span())
            } else if let Some((sym, sp)) = self.eat_any_word_or_string_sym() {
                (MarkupNameTarget::Literal(sym), sp)
            } else {
                break;
            };
            let span = target.span.merge(end_sp);
            out.push(MarkupNameClause {
                target,
                override_name,
                span,
            });
        }
        Ok(())
    }

    /// Parses one or more `item [IS] {ATTRIBUTE | ELEMENT | CONTENT}` entries inside `TYPE [OF]`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`XmlTypeClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_xml_type_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<XmlTypeClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let target = self.parse_data_ref()?;
            let _ignored = self.consume_word("IS");
            let end_sp = self.current_span();
            let node_type = if self.consume_word("ATTRIBUTE") {
                XmlNodeTypeClause::Attribute
            } else if self.consume_word("CONTENT") {
                XmlNodeTypeClause::Content
            } else {
                let _ignored = self.consume_word("ELEMENT");
                XmlNodeTypeClause::Element
            };
            let span = target.span.merge(end_sp);
            out.push(XmlTypeClause {
                target,
                node_type,
                span,
            });
        }
        Ok(())
    }

    /// Parses one or more `SUPPRESS` subclauses (`EVERY ...`, `WHEN ...`, or `item [WHEN ...]`).
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`MarkupSuppressClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_markup_suppress_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<MarkupSuppressClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let sub_start = self.current_span();
            if self.consume_word("WHEN") {
                let conditions = self.parse_markup_suppress_conds();
                out.push(MarkupSuppressClause {
                    subject: MarkupSuppressSubject::Generic {
                        category: MarkupSuppressGenericKind::Any,
                        node_kind: MarkupSuppressNodeKind::Any,
                    },
                    conditions,
                    span: sub_start.merge(self.current_span()),
                });
            } else if self.consume_word("EVERY") {
                let category = if self.consume_word("NUMERIC") {
                    MarkupSuppressGenericKind::Numeric
                } else if self.consume_word("NONNUMERIC") {
                    MarkupSuppressGenericKind::Nonnumeric
                } else {
                    MarkupSuppressGenericKind::Any
                };
                let node_kind = if self.consume_word("ELEMENT") {
                    MarkupSuppressNodeKind::Element
                } else if self.consume_word("ATTRIBUTE") {
                    MarkupSuppressNodeKind::Attribute
                } else if self.consume_word("CONTENT") {
                    MarkupSuppressNodeKind::Content
                } else {
                    MarkupSuppressNodeKind::Any
                };
                let conditions = if self.consume_word("WHEN") {
                    self.parse_markup_suppress_conds()
                } else {
                    Vec::new()
                };
                out.push(MarkupSuppressClause {
                    subject: MarkupSuppressSubject::Generic {
                        category,
                        node_kind,
                    },
                    conditions,
                    span: sub_start.merge(self.current_span()),
                });
            } else {
                let target = self.parse_markup_source_ref()?;
                let conditions = if self.consume_word("WHEN") {
                    self.parse_markup_suppress_conds()
                } else {
                    Vec::new()
                };
                let span = target.span.merge(self.current_span());
                out.push(MarkupSuppressClause {
                    subject: MarkupSuppressSubject::Field(target),
                    conditions,
                    span,
                });
            }
        }
        Ok(())
    }

    /// Parses `[OR]`-separated figurative predicates after `SUPPRESS ... WHEN`.
    pub(super) fn parse_markup_suppress_conds(&mut self) -> Vec<MarkupSuppressCond> {
        let mut conds = Vec::new();
        loop {
            let cond = match self.current_word() {
                Some("ZERO" | "ZEROS" | "ZEROES") => Some(MarkupSuppressCond::Zero),
                Some("SPACE" | "SPACES") => Some(MarkupSuppressCond::Space),
                Some("LOW-VALUE" | "LOW-VALUES") => Some(MarkupSuppressCond::LowValue),
                Some("HIGH-VALUE" | "HIGH-VALUES") => Some(MarkupSuppressCond::HighValue),
                _ => None,
            };
            if let Some(c) = cond {
                self.advance();
                conds.push(c);
                if !self.consume_word("OR") {
                    break;
                }
            } else {
                break;
            }
        }
        conds
    }

    /// Parses `CONVERTING item TO/FROM [JSON] BOOLEAN [USING cond]` entries on `JSON`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    /// * `out` - Output [`JsonBoolClause`] list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_json_converting_clauses(
        &mut self,
        stop_words: &[&str],
        out: &mut Vec<JsonBoolClause>,
    ) -> Result<()> {
        while !self.at_markup_boundary(stop_words) {
            let target = self.parse_data_ref()?;
            let _ignored = self.consume_any_word(&["TO", "FROM"]);
            let _ignored = self.consume_word("JSON");
            let _ignored = self.consume_word("BOOLEAN");
            let (cond_sym, false_sym) = if self.consume_any_word(&["USING", "WHEN"]) {
                let c = self.eat_any_word_or_string_sym().map(|p| p.0);
                let f = if self.consume_word("AND") {
                    self.eat_any_word_or_string_sym().map(|p| p.0)
                } else {
                    None
                };
                (c, f)
            } else {
                (None, None)
            };
            let span = target.span.merge(self.current_span());
            out.push(JsonBoolClause {
                target,
                cond_sym,
                false_sym,
                span,
            });
            let _ignored = self.consume_word("ALSO");
        }
        Ok(())
    }

    /// Parses one or more `target [ROUNDED [MODE IS m]]` destinations until `stop_words` or next verb.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause stop keywords.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_rounded_targets(
        &mut self,
        stop_words: &[&str],
    ) -> Result<Vec<RoundedTarget>> {
        let mut out = Vec::new();
        while !self.at_clause_boundary(stop_words)
            && !matches!(self.current_word(), Some("ON" | "NOT"))
        {
            out.push(self.parse_single_rounded_target()?);
        }
        Ok(out)
    }

    /// Parses a single `target [ROUNDED [MODE IS mode-sym]]`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_single_rounded_target(&mut self) -> Result<RoundedTarget> {
        self.skip_separators();
        let target = if matches!(self.peek().kind, TokenKind::StringLit { .. }) {
            let sp = self.current_span();
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0008TypeMismatch,
                Some(sp),
                String::from("literal is not a numeric or numeric-edited name"),
            ));
            self.advance();
            let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
            DataRef {
                modifier: DataRefModifier::Plain,
                name: QualifiedName {
                    base: dummy,
                    qualifiers: Vec::new(),
                    span: sp,
                },
                subscripts: Vec::new(),
                refmod: None,
                span: sp,
            }
        } else {
            self.parse_data_ref()?
        };
        let rounding = if self.consume_word("ROUNDED") {
            let mode = if self.consume_word("MODE") {
                self.reject_in_pre_cobol2002("ROUNDED MODE", target.span);
                let _ignored = self.consume_word("IS");
                self.eat_word().map(|t| t.0)
            } else {
                None
            };
            RoundingSpec::Rounded(mode)
        } else {
            RoundingSpec::Unrounded
        };
        Ok(RoundedTarget { target, rounding })
    }
}
