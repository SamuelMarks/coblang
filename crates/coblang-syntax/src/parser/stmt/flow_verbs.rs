//! Cohesive `flow_verbs` submodule for `stmt`.

use super::{is_block_terminator_word, is_verb_starter};
use crate::ast::proc_div::DataRefModifier;
use crate::ast::proc_div::{
    AllocateInitClause, AllocateTargetUnit, CloseDispositionSpec, DeleteKind, DivideOrientation,
    EvaluateObject, EvaluateSubject, EvaluateWhenBranch, ExhibitChangedMode, ExhibitNamedMode,
    ExitKind, Expr, NegationMode, PassingMode, Stmt,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};
use coblang_pp::MarginZone;

impl Parser<'_> {
    /// Parses `ALLOCATE {expr CHARACTERS | item} [INITIALIZED [TO expr]] [RETURNING ptr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ALLOCATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_allocate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::AllocateStatement,
            "ALLOCATE",
            start,
        );
        self.advance();
        let target = self.parse_expr()?;
        let unit = if self.consume_word("CHARACTERS") {
            AllocateTargetUnit::ExplicitCharacters
        } else {
            AllocateTargetUnit::BasedOrDefault
        };
        let mut initialized = AllocateInitClause::Uninitialized;
        let mut returning = None;
        while !self.at_clause_boundary(&["END-ALLOCATE"]) {
            if self.consume_word("INITIALIZED") {
                initialized = if self.consume_word("TO") {
                    AllocateInitClause::InitializedTo(self.parse_expr()?)
                } else {
                    AllocateInitClause::InitializedDefault
                };
            } else if self.consume_word("LOC") {
                let _ignored = self.consume_word("IS");
                let _ignored = self.parse_expr()?;
            } else if self.consume_word("RETURNING") {
                returning = Some(self.parse_data_ref()?);
            } else {
                break;
            }
        }
        let _ignored = self.consume_word("END-ALLOCATE");
        Ok(Stmt::Allocate {
            target,
            unit,
            initialized,
            returning,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `ALTER p1 TO [PROCEED TO] p2 ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ALTER` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_alter_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut pairs = Vec::new();
        while !self.at_clause_boundary(&[]) {
            let p1 = self.parse_qualified_name()?;
            let _ignored = self.consume_word("TO");
            let _ignored = self.consume_word("PROCEED");
            let _ignored = self.consume_word("TO");
            let p2 = self.parse_qualified_name()?;
            pairs.push((p1, p2));
        }
        Ok(Stmt::Alter {
            pairs,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `CALL callee [USING ...] [RETURNING ...] [ON EXCEPTION/OVERFLOW ...] [END-CALL]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CALL` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_call_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        use crate::parser::stmt_diag::ConvSite;

        self.check_era_feature(coblang_diag::FeatureRuleKey::CallStatement, "CALL", start);
        self.advance();
        if self.at_word_pair("IN", "THREAD")
            || (self.is_acu_thread_enabled() && self.at_word("THREAD"))
        {
            return self.parse_call_thread_stmt(start);
        }
        let _ignored = self.consume_word("PROTOTYPE");
        let mut async_target = self.try_parse_async_clause(&[])?;
        let leading = self.try_eat_leading_call_convention(ConvSite::CallStmt);
        let callee = self.parse_expr()?;
        if async_target.is_none() {
            async_target = self.try_parse_async_clause(&[
                "USING",
                "RETURNING",
                "GIVING",
                "ON",
                "EXCEPTION",
                "OVERFLOW",
                "NOT",
                "END-CALL",
            ])?;
        }
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::CallStmt, leading);
        let args = self.parse_call_using_args()?;
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::CallStmt, leading);
        if async_target.is_none() {
            async_target = self.try_parse_async_clause(&[
                "RETURNING",
                "GIVING",
                "ON",
                "EXCEPTION",
                "OVERFLOW",
                "NOT",
                "END-CALL",
            ])?;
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
        if async_target.is_none() {
            async_target =
                self.try_parse_async_clause(&["ON", "EXCEPTION", "OVERFLOW", "NOT", "END-CALL"])?;
        }
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::CallStmt, leading);
        self.skip_separators();
        let handlers = self.parse_call_handlers()?;
        if !handlers.on_event.is_empty() {
            self.emit_call_static_on_exception_warning(leading, start);
        }
        let _ignored = self.consume_scope_terminator("END-CALL");
        let span = start.merge(self.current_span());
        if let Some(target) = async_target {
            return Ok(Self::build_async_call_stmt(crate::ast::AsyncCallStmtAst {
                callee,
                args,
                returning,
                target,
                handlers,
                span,
            }));
        }
        Ok(Stmt::Call {
            callee,
            args,
            returning,
            handlers,
            span,
        })
    }

    /// Parses the optional `USING ...` argument list of a `CALL` statement.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_call_using_args(&mut self) -> Result<Vec<crate::ast::proc_div::CallArg>> {
        let mut args = Vec::new();
        if !self.consume_word("USING") {
            return Ok(args);
        }
        let mut sticky_mode = PassingMode::ByReference;
        let mut seen_by_ref = std::collections::BTreeSet::new();
        while !self.at_call_arg_boundary(&[
            "ASYNC",
            "RETURNING",
            "GIVING",
            "ON",
            "EXCEPTION",
            "OVERFLOW",
            "NOT",
            "END-CALL",
        ]) && !self.at_with_linkage_start()
        {
            let arg = self.parse_single_call_arg(sticky_mode)?;
            if let crate::ast::proc_div::CallArg::Value { mode, expr } = &arg {
                sticky_mode = *mode;
                if *mode == PassingMode::ByReference
                    && let Expr::Data(dref) = expr
                    && dref.modifier == DataRefModifier::Plain
                    && dref.subscripts.is_empty()
                    && dref.refmod.is_none()
                    && dref.name.qualifiers.is_empty()
                    && !seen_by_ref.insert(dref.name.base)
                {
                    let orig = self
                        .interner
                        .resolve_original(dref.name.base)
                        .unwrap_or("")
                        .to_owned();
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Others,
                        Some(dref.span),
                        format!("duplicate USING BY REFERENCE item '{orig}'"),
                    ));
                }
            }
            args.push(arg);
        }
        Ok(args)
    }

    /// Emits `STATIC CALL` vs `ON EXCEPTION` conflict warnings on `CALL` statements.
    ///
    /// # Arguments
    ///
    /// * `leading` - Parsed leading `STATIC`/`DYNAMIC` call convention on `CALL`.
    /// * `start` - Opening span of the `CALL` statement.
    pub(super) fn emit_call_static_on_exception_warning(
        &mut self,
        leading: crate::parser::stmt_diag::LeadingConvPresence,
        start: SourceSpan,
    ) {
        if leading == crate::parser::stmt_diag::LeadingConvPresence::Static {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Others,
                Some(start),
                String::from("ON EXCEPTION ignored because of STATIC CALL"),
            ));
        } else if leading == crate::parser::stmt_diag::LeadingConvPresence::Absent
            && self
                .word_directives
                .call_conv_directives
                .iter()
                .rev()
                .find(|(off, _)| *off <= start.start.as_u32())
                .is_some_and(|(_, k)| {
                    *k == crate::parser::word_directives::CallConvDirectiveKind::Static
                })
        {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Others,
                Some(start),
                String::from("STATIC CALL convention ignored because of ON EXCEPTION"),
            ));
        }
    }

    /// Parses `CANCEL target ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CANCEL` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_cancel_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut targets = Vec::new();
        while !self.at_clause_boundary(&[]) {
            targets.push(self.parse_expr()?);
        }
        Ok(Stmt::Cancel {
            targets,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `CLOSE file [WITH LOCK | REEL | UNIT ...] ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CLOSE` verb.
    pub(super) fn parse_close_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        if self.consume_word("WINDOW") {
            self.sink.emit(coblang_diag::Diagnostic::warning(
                coblang_diag::DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(start),
                String::from("GRAPHICAL WINDOW is not implemented"),
            ));
            while !self.at_clause_boundary(&[]) {
                self.advance();
            }
            return Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            };
        }
        let mut files = Vec::new();
        let mut dispositions = Vec::new();
        while !self.at_clause_boundary(&[]) {
            let Some((f, _, _)) = self.eat_word() else {
                break;
            };
            let mut disp = CloseDispositionSpec::Standard;
            loop {
                if self.consume_any_word(&["REEL", "UNIT"]) {
                    let _ignored = self.consume_word("FOR");
                    disp = if self.consume_word("REMOVAL") {
                        CloseDispositionSpec::ReelUnitForRemoval
                    } else {
                        CloseDispositionSpec::ReelUnit
                    };
                } else if self.consume_word("FOR") {
                    if self.consume_word("REMOVAL") {
                        disp = CloseDispositionSpec::ReelUnitForRemoval;
                    }
                } else if self.consume_word("WITH") {
                    if self.consume_word("LOCK") {
                        disp = CloseDispositionSpec::WithLock;
                    } else if self.consume_word_pair("NO", "REWIND") || self.consume_word("NO") {
                        let _ignored = self.consume_word("REWIND");
                        disp = CloseDispositionSpec::WithNoRewind;
                    }
                } else if self.consume_word_pair("NO", "REWIND") {
                    disp = CloseDispositionSpec::WithNoRewind;
                } else if self.consume_word("LOCK") {
                    disp = CloseDispositionSpec::WithLock;
                } else {
                    break;
                }
            }
            files.push(f);
            dispositions.push(disp);
        }
        Stmt::Close {
            files,
            dispositions,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `COMPUTE dst [ROUNDED] ... = expr [ON SIZE ERROR ...] [END-COMPUTE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `COMPUTE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_compute_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let mut targets = Vec::new();
        while !self.at_end_or_period()
            && self.peek().kind != TokenKind::Eq
            && !self.at_word("EQUAL")
            && !self.at_compute_codasyl_assign_op()
        {
            targets.push(self.parse_single_rounded_target()?);
        }
        if self.peek().kind == TokenKind::Eq || self.consume_word("EQUAL") {
            let _ignored = self.consume_word("TO");
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            }
        } else if self.at_compute_codasyl_assign_op() {
            let op_sp = self.current_span();
            let op_kw = self.current_word().unwrap_or("EQUALS");
            if self.dialect.is_strict_standard_cobol()
                && !matches!(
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
                    Some(op_sp),
                    format!(
                        "`COMPUTE ... {op_kw}` does not conform to {}",
                        self.dialect.base_dialect.display_label()
                    ),
                ));
            }
            self.advance();
        } else {
            self.emit_syntax_error(self.current_span(), "expected `=` in COMPUTE statement");
        }
        let expr = self.parse_expr()?;
        let size_error = self.parse_size_error_handlers("END-COMPUTE")?;
        let _ignored = self.consume_scope_terminator("END-COMPUTE");
        if let Some((h_sym, h_sp)) = self
            .first_handle_in_rounded_targets(&targets)
            .or_else(|| self.first_handle_in_expr(&expr))
        {
            self.emit_handle_not_allowed(h_sym, h_sp);
            return Ok(Stmt::Continue {
                after_seconds: None,
                span: start.merge(self.current_span()),
            });
        }
        Ok(Stmt::Compute {
            targets,
            expr,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `CONTINUE [AFTER expr [SECONDS]]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `CONTINUE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_continue_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let after_sp = self.current_span();
        let after_seconds = if self.consume_word("AFTER") {
            let e = self.parse_expr()?;
            let _ignored = self.consume_any_word(&["SECONDS", "SECOND"]);
            let non_conform = self.dialect.base_dialect == coblang_common::Dialect::Cobol2014
                || self
                    .dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::ContinueAfter)
                    .copied()
                    == Some(coblang_diag::FeatureDisposition::Unconformable);
            if non_conform && !self.is_explicitly_relaxed() {
                let lbl = self.dialect.base_dialect.display_label();
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(after_sp),
                    format!("AFTER phrase in CONTINUE statement does not conform to {lbl}"),
                ));
                None
            } else {
                Some(e)
            }
        } else {
            None
        };
        Ok(Stmt::Continue {
            after_seconds,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses ACUCOBOL `DESTROY handle ...`, emitting an `Unfinished` graphical control warning.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DESTROY` verb.
    pub(super) fn parse_destroy_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        self.sink.emit(coblang_diag::Diagnostic::warning(
            coblang_diag::DiagnosticCode::W0006GeneralWarning,
            coblang_diag::WarningGroup::Unfinished,
            Some(start),
            String::from("GRAPHICAL CONTROL is not implemented"),
        ));
        while !self.at_clause_boundary(&[]) {
            self.advance();
        }
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses ACUCOBOL `MODIFY` or `INQUIRE` graphical control property statements.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `MODIFY` or `INQUIRE`.
    pub(super) fn parse_gui_modify_inquire_stmt(&mut self, start: SourceSpan) -> Stmt {
        self.advance();
        while !self.at_clause_boundary(&["END-MODIFY", "END-INQUIRE"]) {
            self.advance();
        }
        let _ignored = self.consume_any_word(&["END-MODIFY", "END-INQUIRE"]);
        Stmt::Continue {
            after_seconds: None,
            span: start.merge(self.current_span()),
        }
    }

    /// Parses `DELETE file [RECORD] [INVALID KEY ...] [END-DELETE]` or `DELETE FILE file ...`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DELETE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_delete_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.reject_in_pre_cobol74("DELETE statement", start);
        self.advance();
        let kind = if self.consume_word("FILE") {
            DeleteKind::PhysicalFile
        } else {
            DeleteKind::Record
        };
        let mut files = Vec::new();
        if kind == DeleteKind::PhysicalFile {
            while !self.at_clause_boundary(&["INVALID", "ON", "EXCEPTION", "NOT", "END-DELETE"])
                && let Some((f, _, _)) = self.eat_word()
            {
                files.push(f);
            }
        } else if let Some((f, _, _)) = self.eat_word() {
            files.push(f);
            let _ignored = self.consume_word("RECORD");
            while !self.at_clause_boundary(&["INVALID", "ON", "EXCEPTION", "NOT", "END-DELETE"]) {
                if self.consume_word("RETRY") {
                    let _ignored = self.parse_retry_phrase(&[
                        "WITH",
                        "NO",
                        "LOCK",
                        "INVALID",
                        "ON",
                        "EXCEPTION",
                        "NOT",
                        "END-DELETE",
                    ])?;
                } else if self.consume_any_word(&["WITH", "NO", "LOCK"]) {
                    // Consume optional DELETE lock modifiers.
                } else {
                    break;
                }
            }
        }
        let handlers = self.parse_invalid_key_or_exception_handlers("END-DELETE")?;
        let _ignored = self.consume_scope_terminator("END-DELETE");
        Ok(Stmt::Delete {
            files,
            kind,
            handlers,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `DISPLAY expr ... [UPON dev] [WITH NO ADVANCING] [ON EXCEPTION ...] [END-DISPLAY]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DISPLAY` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_display_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.parse_display_stmt_m19(start)
    }

    /// Parses `DIVIDE a {INTO | BY} b [GIVING ...] [REMAINDER ...] [ON SIZE ERROR ...] [END-DIVIDE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `DIVIDE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_divide_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let lhs = self.parse_expr()?;
        let orientation = if self.consume_word("BY") {
            DivideOrientation::By
        } else {
            let _ignored = self.consume_word("INTO");
            DivideOrientation::Into
        };
        let mut rhs = None;
        let mut into_targets = Vec::new();
        if orientation == DivideOrientation::By || self.lookahead_has_giving_before_end() {
            rhs = Some(self.parse_expr()?);
        } else {
            into_targets =
                self.parse_rounded_targets(&["GIVING", "REMAINDER", "SIZE", "END-DIVIDE"])?;
        }
        let giving_targets = if self.consume_word("GIVING") {
            self.parse_rounded_targets(&["REMAINDER", "SIZE", "END-DIVIDE"])?
        } else {
            Vec::new()
        };
        let remainder = if self.consume_word("REMAINDER") {
            Some(self.parse_data_ref()?)
        } else {
            None
        };
        let size_error = self.parse_size_error_handlers("END-DIVIDE")?;
        let _ignored = self.consume_scope_terminator("END-DIVIDE");
        Ok(Stmt::Divide {
            orientation,
            lhs,
            rhs,
            into_targets,
            giving_targets,
            remainder,
            size_error,
            span: start.merge(self.current_span()),
        })
    }

    /// Emits the dialect diagnostic for `ENTRY FOR GO TO` and `GO TO ENTRY` (`goto-entry`).
    ///
    /// # Arguments
    ///
    /// * `span` - Diagnostic anchor [`SourceSpan`].
    pub(super) fn emit_goto_entry_dialect_diag(&mut self, span: SourceSpan) {
        let disp = self
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::GotoEntry)
            .or_else(|| {
                self.dialect
                    .feature_rules
                    .get(&coblang_diag::FeatureRuleKey::EntryForGoto)
            })
            .copied()
            .unwrap_or_else(|| match self.dialect.base_dialect {
                coblang_common::Dialect::Gnu | coblang_common::Dialect::Default => {
                    coblang_diag::FeatureDisposition::Warning
                }
                _ if !self.is_explicitly_relaxed() => {
                    coblang_diag::FeatureDisposition::Unconformable
                }
                _ => coblang_diag::FeatureDisposition::Warning,
            });
        match disp {
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete => {
                if !self
                    .dialect
                    .driver_flags
                    .contains(coblang_diag::DriverDialectFlag::SuppressDialectWarnings)
                {
                    self.sink.emit(coblang_diag::Diagnostic::warning(
                        coblang_diag::DiagnosticCode::W0006GeneralWarning,
                        coblang_diag::WarningGroup::Others,
                        Some(span),
                        String::from("ENTRY FOR GO TO used"),
                    ));
                }
            }
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable => {
                let lbl = self.dialect.base_dialect.display_label();
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(span),
                    format!("ENTRY FOR GO TO does not conform to {lbl}"),
                ));
            }
        }
    }

    /// Parses `ENTRY [conv] "name" [USING ...] [WITH ... LINKAGE]` or `ENTRY FOR GO [TO] name`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `ENTRY` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_entry_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        use crate::parser::stmt_diag::ConvSite;

        self.advance();
        if self.at_word("FOR") && self.peek_word_at(1, "GO") {
            self.advance();
            self.advance();
            let _ignored = self.consume_word("TO");
            let (entry_name, _) = if let Some(p) = self.eat_any_word_or_string_sym() {
                p
            } else {
                (self.interner.intern("__MISSING_ENTRY")?, start)
            };
            self.emit_goto_entry_dialect_diag(start);
            return Ok(Stmt::EntryForGoTo {
                entry_name,
                span: start.merge(self.current_span()),
            });
        }
        self.check_era_feature(coblang_diag::FeatureRuleKey::EntryStatement, "ENTRY", start);
        let leading = self.try_eat_leading_call_convention(ConvSite::EntryStmt);
        let (entry_name, _) = if let Some(p) = self.eat_any_word_or_string_sym() {
            p
        } else {
            (self.interner.intern("__MISSING_ENTRY")?, start)
        };
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::EntryStmt, leading);
        let using_params = if self.consume_word("USING") {
            self.parse_formal_using_list()
        } else {
            Vec::new()
        };
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::EntryStmt, leading);
        if self.consume_any_word(&["RETURNING", "GIVING"])
            && !self.consume_any_word(&["OMITTED", "NOTHING"])
        {
            let _ignored = self.eat_word();
        }
        let _ignored = self.try_eat_with_linkage_clause(ConvSite::EntryStmt, leading);
        Ok(Stmt::Entry {
            entry_name,
            using_params,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `EVALUATE subject [ALSO ...] WHEN ... [WHEN OTHER ...] [END-EVALUATE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `EVALUATE` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_evaluate_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::EvaluateStatement,
            "EVALUATE",
            start,
        );
        self.advance();
        let mut subjects = vec![self.parse_evaluate_subject()?];
        while self.consume_word("ALSO") {
            subjects.push(self.parse_evaluate_subject()?);
        }

        let mut branches = Vec::new();
        let mut when_other = Vec::new();

        while self.at_word("WHEN") {
            if self.peek_word_at(1, "OTHER") {
                let when_other_span = self.current_span();
                self.advance();
                self.advance();
                when_other = self.parse_stmt_block(&["END-EVALUATE"])?;
                if when_other.is_empty() {
                    self.emit_configured_missing_statement(when_other_span, "WHEN OTHER");
                }
                break;
            }
            let diag_idx_before_when = self.sink.diagnostics().len();
            let mut last_when_span = self.current_span();
            let mut alternatives = Vec::new();
            while self.at_word("WHEN") && !self.peek_word_at(1, "OTHER") {
                last_when_span = self.current_span();
                self.advance();
                let mut col_idx = 0_usize;
                let mut tuple = vec![self.parse_evaluate_object(subjects.get(col_idx))?];
                while self.consume_word("ALSO") {
                    col_idx += 1;
                    tuple.push(self.parse_evaluate_object(subjects.get(col_idx))?);
                }
                let mut had_multi_or_err = false;
                if subjects.len() == 1 {
                    while self.consume_word("OR") {
                        let extra = self.parse_evaluate_object(subjects.first())?;
                        alternatives.push(vec![extra]);
                    }
                } else {
                    while self.at_word("OR") {
                        let or_span = self.current_span();
                        self.advance();
                        if !had_multi_or_err {
                            self.emit_syntax_error(or_span, "invalid conditional expression");
                            had_multi_or_err = true;
                        }
                        let _ignored = self.parse_evaluate_object(subjects.first())?;
                    }
                }
                if !had_multi_or_err && tuple.len() != subjects.len() {
                    self.emit_syntax_error(last_when_span, "wrong number of WHEN parameters");
                }
                alternatives.push(tuple);
                if self.at_word("ELSE") {
                    self.emit_syntax_error(self.current_span(), "syntax error, unexpected ELSE");
                    self.advance();
                    if let Some((_, id_sp, _)) = self.eat_word() {
                        self.emit_syntax_error(id_sp, "syntax error, unexpected Identifier");
                    }
                }
            }
            let when_had_syntax_err = self
                .sink
                .diagnostics()
                .get(diag_idx_before_when..)
                .is_some_and(|slice| slice.iter().any(|d| d.message.starts_with("syntax error")));
            let body = self.parse_stmt_block(&["WHEN", "END-EVALUATE"])?;
            if when_had_syntax_err {
                self.emit_syntax_error(last_when_span, "WHEN without imperative statement");
            } else if body.is_empty() {
                if self.at_word("WHEN") {
                    if self.is_explicitly_relaxed() {
                        self.sink.emit(coblang_diag::Diagnostic::warning(
                            coblang_diag::DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Others,
                            Some(last_when_span),
                            String::from("fall-through to WHEN OTHER"),
                        ));
                    } else {
                        self.emit_syntax_error(
                            last_when_span,
                            "fall-through to WHEN OTHER is not allowed",
                        );
                    }
                } else {
                    self.emit_missing_when_statement(self.current_span());
                }
            }
            branches.push(EvaluateWhenBranch { alternatives, body });
        }

        let _ignored = self.consume_scope_terminator("END-EVALUATE");
        Ok(Stmt::Evaluate {
            subjects,
            branches,
            when_other,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses one `EVALUATE` selection subject (`TRUE`, `FALSE`, condition, or value expression).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_evaluate_subject(&mut self) -> Result<EvaluateSubject> {
        if self.at_word("TRUE") || self.at_word("FALSE") || self.subject_is_boolean_condition() {
            Ok(EvaluateSubject::Condition(self.parse_condition()?))
        } else {
            Ok(EvaluateSubject::Expr(self.parse_expr()?))
        }
    }

    /// Parses one `WHEN` selection object (`ANY`, `TRUE`/`FALSE`, partial predicate, `[NOT] low [THRU high]`, or condition).
    ///
    /// # Arguments
    ///
    /// * `subj_opt` - Corresponding `EVALUATE` column subject, if present.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_evaluate_object(
        &mut self,
        subj_opt: Option<&EvaluateSubject>,
    ) -> Result<EvaluateObject> {
        if self.consume_word("ANY") {
            return Ok(EvaluateObject::Any);
        }
        if self.at_word("TRUE") || self.at_word("FALSE") {
            return Ok(EvaluateObject::Condition(self.parse_condition()?));
        }
        if let Some(EvaluateSubject::Expr(subj_expr)) = subj_opt
            && self.starts_eval_post_subject_predicate()
        {
            let start = self.current_span();
            let cond = self.parse_post_subject_condition(subj_expr.clone(), start)?;
            return Ok(EvaluateObject::Condition(cond));
        }
        let saved = self.pos;
        let negated = if self.consume_word("NOT") {
            NegationMode::Negated
        } else {
            NegationMode::Positive
        };
        if self.when_object_is_boolean_condition(subj_opt) {
            self.pos = saved;
            return Ok(EvaluateObject::Condition(self.parse_condition()?));
        }
        let low = self.parse_expr()?;
        let high = if self.consume_any_word(&["THRU", "THROUGH"]) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(EvaluateObject::Range { negated, low, high })
    }

    /// Returns `true` when `WHEN` starts a partial sign, class, or relational predicate (`WHEN NEGATIVE`, `WHEN = "A"`, `WHEN < 32`, `WHEN IS ZERO`).
    #[must_use]
    pub(super) fn starts_eval_post_subject_predicate(&self) -> bool {
        let mut idx = self.pos;
        let had_is = if matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Word { sym, .. }) if self.sym_str(*sym) == "IS"
        ) {
            idx += 1;
            true
        } else {
            false
        };
        if matches!(
            self.tokens.get(idx).map(|t| &t.kind),
            Some(TokenKind::Word { sym, .. }) if self.sym_str(*sym) == "NOT"
        ) {
            idx += 1;
        }
        let Some(tok) = self.tokens.get(idx) else {
            return false;
        };
        match tok.kind {
            TokenKind::Eq
            | TokenKind::Ne
            | TokenKind::Lt
            | TokenKind::Le
            | TokenKind::Gt
            | TokenKind::Ge => true,
            TokenKind::Word { sym, .. } => {
                let w = self.sym_str(sym);
                matches!(
                    w,
                    "POSITIVE"
                        | "NEGATIVE"
                        | "NUMERIC"
                        | "ALPHABETIC"
                        | "ALPHABETIC-LOWER"
                        | "ALPHABETIC-UPPER"
                        | "EQUAL"
                        | "EQUALS"
                        | "GREATER"
                        | "LESS"
                ) || (had_is && matches!(w, "ZERO" | "ZEROS" | "ZEROES"))
            }
            _ => false,
        }
    }

    /// Checks whether a `WHEN` object should be parsed as a full boolean [`crate::ast::Condition`]
    /// rather than a value/range operand, accounting for compound `WHEN val1 OR val2` under `EVALUATE expr`.
    ///
    /// # Arguments
    ///
    /// * `subj_opt` - Corresponding selection subject, if any.
    #[must_use]
    pub(super) fn when_object_is_boolean_condition(
        &self,
        subj_opt: Option<&EvaluateSubject>,
    ) -> bool {
        if matches!(subj_opt, Some(EvaluateSubject::Condition(_))) {
            if matches!(self.peek().kind, TokenKind::IntegerLit(_)) {
                let next_is_range_or_body = self.peek_word_str_at(1).is_some_and(|w| {
                    matches!(w, "THRU" | "THROUGH" | "ALSO" | "WHEN" | "END-EVALUATE")
                        || is_verb_starter(Some(w))
                });
                if next_is_range_or_body {
                    return false;
                }
            }
            return true;
        }
        if !matches!(subj_opt, Some(EvaluateSubject::Expr(_))) {
            return self.subject_is_boolean_condition();
        }
        let mut idx = self.pos;
        let mut depth = 0_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Eq
                | TokenKind::Ne
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge => {
                    if depth == 0 {
                        return true;
                    }
                }
                TokenKind::Word { sym, .. } if depth == 0 => {
                    let w = self.sym_str(sym);
                    if matches!(w, "OR" | "AND" | "ALSO" | "WHEN" | "END-EVALUATE")
                        || is_verb_starter(Some(w))
                    {
                        return false;
                    }
                    if matches!(
                        w,
                        "EQUAL" | "EQUALS" | "GREATER" | "LESS" | "NUMERIC" | "ALPHABETIC"
                    ) {
                        return true;
                    }
                }
                TokenKind::Period => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Checks whether upcoming tokens before `ALSO`/`WHEN`/`END-EVALUATE` contain relational/boolean operators.
    #[must_use]
    pub(super) fn subject_is_boolean_condition(&self) -> bool {
        let mut idx = self.pos;
        let mut depth = 0_u32;
        while let Some(tok) = self.tokens.get(idx) {
            match tok.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Eq
                | TokenKind::Ne
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge => {
                    if depth == 0 {
                        return true;
                    }
                }
                TokenKind::Word { sym, .. } if depth == 0 => {
                    let w = self.sym_str(sym);
                    if matches!(w, "ALSO" | "WHEN" | "END-EVALUATE") || is_verb_starter(Some(w)) {
                        return false;
                    }
                    if matches!(
                        w,
                        "AND"
                            | "OR"
                            | "EQUAL"
                            | "EQUALS"
                            | "GREATER"
                            | "LESS"
                            | "NUMERIC"
                            | "ALPHABETIC"
                    ) {
                        return true;
                    }
                }
                TokenKind::Period => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Parses `EXHIBIT [NAMED] [CHANGED] expr ... [UPON device]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `EXHIBIT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_exhibit_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        if self.dialect.is_strict_standard_cobol()
            && !self.dialect.explicit_reserved_words.contains("EXHIBIT")
        {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                Some(start),
                format!(
                    "EXHIBIT does not conform to {}",
                    self.dialect.base_dialect.display_label()
                ),
            ));
        }
        self.advance();
        let mut named = ExhibitNamedMode::ValuesOnly;
        let mut changed = ExhibitChangedMode::Always;
        loop {
            if self.consume_word("NAMED") {
                named = ExhibitNamedMode::Named;
            } else if self.consume_word("CHANGED") {
                changed = ExhibitChangedMode::ChangedOnly;
            } else {
                break;
            }
        }
        let mut operands = Vec::new();
        while !self.at_clause_boundary(&["UPON"]) {
            operands.push(self.parse_expr()?);
        }
        let upon = if self.consume_word("UPON") {
            self.eat_word().map(|t| t.0)
        } else {
            None
        };
        Ok(Stmt::Exhibit {
            named,
            changed,
            operands,
            upon,
            span: start.merge(self.current_span()),
        })
    }

    /// Parses `EXIT [PROGRAM | PARAGRAPH | SECTION | PERFORM [CYCLE] | FUNCTION | METHOD]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of the `EXIT` verb.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_exit_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        let kind = if self.consume_word("PROGRAM") {
            let ret = if self.consume_any_word(&["RETURNING", "GIVING"]) {
                Some(self.parse_expr()?)
            } else {
                if self.consume_word("RAISING") {
                    let _ignored = self.consume_word("EXCEPTION");
                    let _ignored = self.consume_word("LAST");
                    let _ignored = self.eat_word();
                }
                None
            };
            ExitKind::Program(ret)
        } else if self.consume_word("PARAGRAPH") {
            self.reject_in_pre_cobol2002("EXIT PARAGRAPH", start);
            ExitKind::Paragraph
        } else if self.consume_word("SECTION") {
            self.reject_in_pre_cobol2002("EXIT SECTION", start);
            ExitKind::Section
        } else if self.consume_word("PERFORM") {
            self.reject_in_pre_cobol2002("EXIT PERFORM", start);
            if self.consume_word("CYCLE") {
                ExitKind::PerformCycle
            } else {
                ExitKind::PerformBreak
            }
        } else if self.consume_word("FUNCTION") {
            self.reject_in_pre_cobol2002("EXIT FUNCTION", start);
            ExitKind::Function
        } else if self.consume_word("METHOD") {
            self.reject_in_pre_cobol2002("EXIT METHOD", start);
            ExitKind::Method
        } else {
            if let TokenKind::Word { area, .. } = self.peek().kind
                && area != MarginZone::AreaA
                && !self.current_word().is_some_and(is_block_terminator_word)
                && !is_verb_starter(self.current_word())
                && !self.at_section_header()
            {
                let bad_sp = self.current_span();
                self.emit_syntax_error(bad_sp, "syntax error, unexpected Identifier");
                while !self.at_end_or_period()
                    && !self.current_word().is_some_and(is_block_terminator_word)
                {
                    self.advance();
                }
            }
            ExitKind::PlainEndpoint
        };
        Ok(Stmt::Exit {
            kind,
            span: start.merge(self.current_span()),
        })
    }
}
