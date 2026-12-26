//! Cohesive `arith_expr` submodule for `expr_cond`.

use super::conditions::{
    abbrev_has_omitted_op, flip_leftmost_abbrev_leaf, is_boolean_bit_ast_expr,
    is_condition_terminator, negate_rel_op,
};
use super::{AbbrevParentOp, CondOrigin, condition_span};
use crate::ast::data_div::ValueAtom;
use crate::ast::proc_div::{
    AbbrevLogicOp, AbbrevRhs, BinaryOp, CallArg, ClassCheckKind, Condition, Expr, NegationMode,
    PassingMode, RelOp, TruthValue,
};
use crate::parser::Parser;
use crate::token::{LiteralSign, TokenKind};
use coblang_common::{Dialect, Result, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};

impl Parser<'_> {
    /// Returns `true` when the `(` at `tokens[self.pos]` contains a `:` at depth `1` before `)`.
    #[must_use]
    pub(super) fn lparen_has_top_level_colon(&self) -> bool {
        let mut idx = self.pos + 1;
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
                TokenKind::Colon if depth == 1 => return true,
                TokenKind::Period | TokenKind::Eof => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    /// Parses one argument inside `CALL` or inline `::` method invocation.
    ///
    /// # Arguments
    ///
    /// * `default_mode` - Active sticky `BY REFERENCE/CONTENT/VALUE` mode.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_single_call_arg(&mut self, default_mode: PassingMode) -> Result<CallArg> {
        let _ignored = self.consume_word("BY");
        let mode = if self.consume_word("VALUE") {
            PassingMode::ByValue
        } else if self.consume_word("CONTENT") {
            PassingMode::ByContent
        } else if self.consume_word("REFERENCE") {
            PassingMode::ByReference
        } else {
            default_mode
        };
        if self.at_word("OMITTED") {
            let sp = self.current_span();
            self.advance();
            return Ok(CallArg::Omitted(sp));
        }
        let had_sign_mod = self.consume_any_word(&["UNSIGNED", "SIGNED"]);
        if had_sign_mod || self.consume_word("SIZE") {
            let _ignored = self.consume_word("SIZE");
            let _ignored = self.consume_word("IS");
            if !self.consume_any_word(&["AUTO", "DEFAULT"])
                && matches!(self.peek().kind, TokenKind::IntegerLit(_))
            {
                self.advance();
            }
        }
        let expr = self.parse_expr()?;
        Ok(CallArg::Value { mode, expr })
    }

    /// Peeks binary operator and `(left_bp, right_bp)` at current token.
    #[must_use]
    pub(super) fn peek_infix_op(&self) -> Option<(BinaryOp, u8, u8)> {
        match self.peek().kind {
            TokenKind::Ampersand => Some((BinaryOp::Concat, 2, 3)),
            TokenKind::Word { sym, .. } if !self.declared_data_names.contains(&sym) => {
                match self.kw_str(sym) {
                    "B-OR" => Some((BinaryOp::BitOr, 4, 5)),
                    "B-XOR" => Some((BinaryOp::BitXor, 6, 7)),
                    "B-AND" => Some((BinaryOp::BitAnd, 8, 9)),
                    _ => None,
                }
            }
            TokenKind::Plus => Some((BinaryOp::Add, 10, 11)),
            TokenKind::Minus => Some((BinaryOp::Sub, 10, 11)),
            TokenKind::Star => Some((BinaryOp::Mul, 12, 13)),
            TokenKind::Slash => Some((BinaryOp::Div, 12, 13)),
            TokenKind::StarStar => Some((BinaryOp::Pow, 14, 15)),
            _ => None,
        }
    }

    /// Returns `true` if the current token is `+`, `-`, or an explicitly signed numeric literal.
    #[must_use]
    pub(super) fn peek_starts_with_sign(&self) -> bool {
        match self.peek().kind {
            TokenKind::Plus | TokenKind::Minus => true,
            TokenKind::IntegerLit(sym) | TokenKind::FloatLit(sym) => {
                let s = self.sym_str(sym);
                s.starts_with('+') || s.starts_with('-')
            }
            TokenKind::DecimalLit { sign, .. } => sign != LiteralSign::Unsigned,
            _ => false,
        }
    }

    /// Consumes and returns a literal [`Expr`] if the current token is an `IntegerLit`, `DecimalLit`,
    /// or `FloatLit` with explicit `+`/`-` sign.
    pub(super) fn try_eat_tight_signed_literal(&mut self) -> Option<Expr> {
        if self.in_fn_arg_list > 0 || self.preceded_by_separator() {
            return None;
        }
        let span = self.current_span();
        let atom = match self.peek().kind.clone() {
            TokenKind::IntegerLit(sym) | TokenKind::FloatLit(sym) => {
                let s = self.sym_str(sym);
                if !(s.starts_with('+') || s.starts_with('-')) {
                    return None;
                }
                if matches!(self.peek().kind, TokenKind::IntegerLit(_)) {
                    ValueAtom::Integer(sym)
                } else {
                    ValueAtom::Float(sym)
                }
            }
            TokenKind::DecimalLit {
                digits,
                scale,
                sign,
            } if sign != LiteralSign::Unsigned => ValueAtom::Decimal {
                digits,
                scale,
                sign,
            },
            _ => return None,
        };
        self.advance();
        Some(Expr::Literal { atom, span })
    }

    /// Parses a full boolean [`Condition`] (`OR` -> `AND` -> `NOT` -> relation/class/sign/condition-name).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_condition(&mut self) -> Result<Condition> {
        let (cond, origin) = self.parse_or_condition_with_origin()?;
        if let CondOrigin::NonBoolean(sp) = origin {
            self.emit_syntax_error(sp, "incomplete expression");
        }
        Ok(cond)
    }

    /// Parses `OR`-conjoined conditions while tracking [`CondOrigin`].
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_or_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
        let (mut lhs, mut lhs_orig) = self.parse_xor_condition_with_origin()?;
        while self.consume_word("OR") {
            let lhs_was_bool = lhs_orig == CondOrigin::Boolean;
            if let CondOrigin::NonBoolean(sp) = lhs_orig {
                self.emit_syntax_error(sp, "invalid conditional expression");
                lhs_orig = CondOrigin::Boolean;
            }
            let (rhs, rhs_orig) = self.parse_xor_condition_with_origin()?;
            if lhs_was_bool && let CondOrigin::NonBoolean(sp) = rhs_orig {
                self.emit_syntax_error(
                    sp,
                    "invalid expression: boolean expected with logical operator",
                );
            }
            let span = condition_span(&lhs).merge(condition_span(&rhs));
            lhs = Condition::Or {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Ok((lhs, lhs_orig))
    }

    /// Returns `true` when `XOR` at the cursor acts as the ISO/IEC 1989:2023 logical operator (not a pre-2023 user data-name).
    #[must_use]
    pub(super) fn at_active_xor_operator(&self) -> bool {
        match self.peek_non_sep_at(0).map(|t| &t.kind) {
            Some(TokenKind::Word { sym, .. }) if self.kw_str(*sym) == "XOR" => {
                !self.declared_data_names.contains(sym) || self.dialect.is_reserved_word("XOR")
            }
            _ => false,
        }
    }

    /// Parses `XOR`-conjoined conditions (`AND > XOR > OR` precedence, `ISO/IEC 1989:2023`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_xor_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
        let (mut lhs, mut lhs_orig) = self.parse_and_condition_with_origin()?;
        while self.at_active_xor_operator() {
            let xor_sp = self.current_span();
            self.advance();
            self.check_cobol2023_feature("XOR logical operator", xor_sp);
            let lhs_was_bool = lhs_orig == CondOrigin::Boolean;
            if let CondOrigin::NonBoolean(sp) = lhs_orig {
                self.emit_syntax_error(sp, "invalid conditional expression");
                lhs_orig = CondOrigin::Boolean;
            }
            let (rhs, rhs_orig) = self.parse_and_condition_with_origin()?;
            if lhs_was_bool && let CondOrigin::NonBoolean(sp) = rhs_orig {
                self.emit_syntax_error(
                    sp,
                    "invalid expression: boolean expected with logical operator",
                );
            }
            let span = condition_span(&lhs).merge(condition_span(&rhs));
            lhs = Condition::Xor {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Ok((lhs, lhs_orig))
    }

    /// Parses `AND`-conjoined conditions while tracking [`CondOrigin`].
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_and_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
        let (mut lhs, mut lhs_orig) = self.parse_not_condition_with_origin()?;
        while self.consume_word("AND") {
            let lhs_was_bool = lhs_orig == CondOrigin::Boolean;
            if let CondOrigin::NonBoolean(sp) = lhs_orig {
                self.emit_syntax_error(sp, "invalid conditional expression");
                lhs_orig = CondOrigin::Boolean;
            }
            let (rhs, rhs_orig) = self.parse_not_condition_with_origin()?;
            if lhs_was_bool && let CondOrigin::NonBoolean(sp) = rhs_orig {
                self.emit_syntax_error(
                    sp,
                    "invalid expression: boolean expected with logical operator",
                );
            }
            let span = condition_span(&lhs).merge(condition_span(&rhs));
            lhs = Condition::And {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Ok((lhs, lhs_orig))
    }

    /// Parses optional leading `NOT` condition negation while preserving [`CondOrigin`].
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_not_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
        if self.at_word("NOT") {
            self.enter_depth()?;
            let start = self.current_span();
            self.advance();
            self.skip_separators();
            let next_is_paren_cond =
                self.peek().kind == TokenKind::LParen && self.paren_contains_condition_syntax();
            let inner_res = self.parse_not_condition_with_origin();
            self.exit_depth();
            let (inner, orig) = inner_res?;
            if !next_is_paren_cond
                && let Condition::Relation {
                    subject,
                    op,
                    mut rhs,
                    span,
                } = inner
            {
                flip_leftmost_abbrev_leaf(&mut rhs);
                return Ok((
                    Condition::Relation {
                        subject,
                        op,
                        rhs,
                        span: start.merge(span),
                    },
                    orig,
                ));
            }
            let span = start.merge(condition_span(&inner));
            Ok((
                Condition::Not {
                    inner: Box::new(inner),
                    span,
                },
                orig,
            ))
        } else {
            self.parse_primary_condition_with_origin()
        }
    }

    /// Parses a primary condition (`(cond)`, `TRUE`/`FALSE`, class/sign/omitted check, relation + abbreviated tail, or `88` ref).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_primary_condition_with_origin(
        &mut self,
    ) -> Result<(Condition, CondOrigin)> {
        self.tick()?;
        self.skip_separators();
        if self.peek().kind == TokenKind::LParen && self.paren_contains_condition_syntax() {
            self.enter_depth()?;
            self.enter_paren();
            let cond_res = self.parse_condition();
            let _ignored = self.exit_paren();
            self.exit_depth();
            return Ok((cond_res?, CondOrigin::Boolean));
        }

        if self.at_word("TRUE") {
            let sp = self.current_span();
            self.advance();
            return Ok((
                Condition::BooleanConst {
                    value: TruthValue::True,
                    span: sp,
                },
                CondOrigin::Boolean,
            ));
        }
        if self.at_word("FALSE") {
            let sp = self.current_span();
            self.advance();
            return Ok((
                Condition::BooleanConst {
                    value: TruthValue::False,
                    span: sp,
                },
                CondOrigin::Boolean,
            ));
        }

        if let TokenKind::Word { sym, .. } = self.peek().kind
            && !self.declared_data_names.contains(&sym)
        {
            let kw = self.kw_str(sym);
            if matches!(
                kw,
                "IF" | "EVALUATE" | "PERFORM" | "SEARCH" | "MOVE" | "COMPUTE" | "DISPLAY" | "STOP"
            ) {
                let sp = self.current_span();
                let bad_kw = kw.to_owned();
                self.emit_syntax_error(sp, &format!("syntax error, unexpected {bad_kw}"));
                self.advance();
                return Ok((
                    Condition::BooleanConst {
                        value: TruthValue::False,
                        span: sp,
                    },
                    CondOrigin::Boolean,
                ));
            }
        }

        let errs_before = self.sink.error_count();
        let subject = self.parse_expr()?;
        let had_expr_err = self.sink.error_count() > errs_before;
        let start = subject.span();
        let (cond, mut orig) = self.parse_post_subject_condition_with_origin(subject, start)?;
        if had_expr_err {
            orig = CondOrigin::Boolean;
        }
        Ok((cond, orig))
    }

    /// Parses `[IS] [NOT] {OMITTED | Sign | Class | RelOp | CustomClass}` after `subject`, or falls back.
    ///
    /// # Arguments
    ///
    /// * `subject` - Parsed left-hand / subject expression.
    /// * `start` - Start span of `subject`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_post_subject_condition(
        &mut self,
        subject: Expr,
        start: SourceSpan,
    ) -> Result<Condition> {
        Ok(self
            .parse_post_subject_condition_with_origin(subject, start)?
            .0)
    }

    /// Parses post-subject condition predicates while returning [`CondOrigin`].
    ///
    /// # Arguments
    ///
    /// * `subject` - Parsed left-hand / subject expression.
    /// * `start` - Start span of `subject`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_post_subject_condition_with_origin(
        &mut self,
        subject: Expr,
        start: SourceSpan,
    ) -> Result<(Condition, CondOrigin)> {
        let saved_pos = self.pos;
        let had_is = self.consume_word("IS");
        let polarity = if self.consume_word("NOT") {
            NegationMode::Negated
        } else {
            NegationMode::Positive
        };

        if let Some(res) = self.try_parse_omitted_or_specified(&subject, polarity, start) {
            return Ok(res);
        }

        if let Some(sign) = self.try_eat_sign_keyword()
            && !self.looks_like_rel_op_continuation()
        {
            return Ok((
                Condition::SignCheck {
                    subject,
                    polarity,
                    sign,
                    span: start.merge(self.current_span()),
                },
                CondOrigin::Boolean,
            ));
        }

        if let Some(class) = self.try_eat_builtin_class_keyword() {
            return Ok((
                Condition::ClassCheck {
                    subject,
                    polarity,
                    class,
                    span: start.merge(self.current_span()),
                },
                CondOrigin::Boolean,
            ));
        }

        if let Some(base_op) = self.try_eat_rel_op_without_not() {
            return self.parse_rel_op_tail_with_origin(subject, start, polarity, base_op);
        }

        if (had_is || polarity == NegationMode::Negated) && self.peek().kind == TokenKind::LParen {
            self.emit_syntax_error(start, "invalid expression: unfinished expression");
            self.enter_paren();
            while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                self.advance();
            }
            let _ignored = self.exit_paren();
            while !self.at_eof()
                && !self.at_period()
                && !is_condition_terminator(self.current_word())
                && !crate::parser::stmt::is_verb_starter(self.current_word())
            {
                self.advance();
            }
            let (cond, _) = self.fallback_condition_from_subject(subject, start)?;
            return Ok((cond, CondOrigin::Boolean));
        }

        if had_is
            && matches!(
                self.peek().kind,
                TokenKind::StringLit { .. }
                    | TokenKind::IntegerLit(_)
                    | TokenKind::DecimalLit { .. }
                    | TokenKind::FloatLit(_)
            )
        {
            self.emit_syntax_error(self.current_span(), "syntax error, unexpected Literal");
            self.advance();
            let (cond, _) = self.fallback_condition_from_subject(subject, start)?;
            return Ok((cond, CondOrigin::Boolean));
        }

        // Custom `SPECIAL-NAMES` `CLASS` check: `expr [IS] [NOT] custom-class-name`!
        let next_is_declared_class = match self.peek().kind {
            TokenKind::Word { sym, .. } => self.declared_classes.contains(&sym),
            _ => false,
        };
        if (had_is || polarity == NegationMode::Negated || next_is_declared_class)
            && !is_condition_terminator(self.current_word())
            && let Some((cls_sym, cls_sp, _)) = self.eat_word()
        {
            if !next_is_declared_class {
                self.emit_syntax_error(cls_sp, "syntax error, unexpected Identifier");
            }
            return Ok((
                Condition::ClassCheck {
                    subject,
                    polarity,
                    class: ClassCheckKind::Custom(cls_sym),
                    span: start.merge(cls_sp),
                },
                CondOrigin::Boolean,
            ));
        }

        self.pos = saved_pos;
        self.fallback_condition_from_subject(subject, start)
    }

    /// Parses an `OMITTED` or ISO-2014 `SPECIFIED` formal-parameter condition tail when `subject` is a `DataRef`.
    ///
    /// # Arguments
    ///
    /// * `subject` - Tested subject [`Expr`].
    /// * `polarity` - Leading `NOT` [`NegationMode`].
    /// * `start` - Start [`SourceSpan`] of `subject`.
    pub(super) fn try_parse_omitted_or_specified(
        &mut self,
        subject: &Expr,
        polarity: NegationMode,
        start: SourceSpan,
    ) -> Option<(Condition, CondOrigin)> {
        let Expr::Data(target) = subject else {
            return None;
        };
        if self.consume_word("OMITTED") {
            return Some((
                Condition::OmittedCheck {
                    target: target.clone(),
                    polarity,
                    span: start.merge(self.current_span()),
                },
                CondOrigin::Boolean,
            ));
        }
        if !self.at_word("SPECIFIED") {
            return None;
        }
        let sp_kw = self.current_span();
        self.advance();
        if self.dialect.is_strict_standard_cobol()
            && self
                .dialect
                .base_dialect
                .standard_era()
                .is_some_and(|e| e < coblang_common::StandardEra::Cobol2014)
        {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(sp_kw),
                String::from("IS SPECIFIED condition does not conform to active dialect"),
            ));
        }
        let inv_polarity = match polarity {
            NegationMode::Positive => NegationMode::Negated,
            NegationMode::Negated => NegationMode::Positive,
        };
        Some((
            Condition::OmittedCheck {
                target: target.clone(),
                polarity: inv_polarity,
                span: start.merge(sp_kw),
            },
            CondOrigin::Boolean,
        ))
    }

    /// Parses the right-hand side and abbreviated continuation of a relational operator.
    ///
    /// # Arguments
    ///
    /// * `subject` - Left-hand relational subject expression.
    /// * `start` - Start span of `subject`.
    /// * `polarity` - Optional `NOT` negation before the relational operator.
    /// * `base_op` - Base [`RelOp`] before negation.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_rel_op_tail_with_origin(
        &mut self,
        subject: Expr,
        start: SourceSpan,
        polarity: NegationMode,
        base_op: RelOp,
    ) -> Result<(Condition, CondOrigin)> {
        if self.peek().kind == TokenKind::Eq {
            self.emit_syntax_error(
                self.current_span(),
                "invalid expression: unfinished expression",
            );
            self.advance();
        }
        let op = if polarity == NegationMode::Negated {
            negate_rel_op(base_op)
        } else {
            base_op
        };
        let first_obj = self.parse_expr()?;
        let obj_sp = first_obj.span();
        let first_leaf = AbbrevRhs::Leaf {
            negated: NegationMode::Positive,
            op: None,
            object: first_obj,
            span: obj_sp,
        };
        let rhs = self.parse_abbrev_tail(first_leaf)?;
        Ok((
            Condition::Relation {
                subject,
                op,
                rhs,
                span: start.merge(self.current_span()),
            },
            CondOrigin::Boolean,
        ))
    }

    /// Converts a standalone `Expr` with no trailing predicate into `ConditionRef` or `subject <> 0`.
    ///
    /// # Arguments
    ///
    /// * `subject` - Parsed expression.
    /// * `start` - Expression span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn fallback_condition_from_subject(
        &mut self,
        subject: Expr,
        start: SourceSpan,
    ) -> Result<(Condition, CondOrigin)> {
        if let Expr::Data(dref) = subject {
            let sym = dref.name.base;
            let is_known_bool_bit =
                self.declared_data_names.contains(&sym) && !self.non_cond_data_names.contains(&sym);
            let origin = if dref.refmod.is_none()
                && (self.condition_names.contains(&sym)
                    || is_known_bool_bit
                    || (dref.subscripts.is_empty() && !self.non_cond_data_names.contains(&sym)))
            {
                CondOrigin::Boolean
            } else {
                CondOrigin::NonBoolean(start)
            };
            Ok((Condition::ConditionRef(dref), origin))
        } else {
            let is_iso_bool_expr = matches!(
                self.dialect.base_dialect,
                Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
            ) && is_boolean_bit_ast_expr(&subject);
            let origin = if is_iso_bool_expr {
                CondOrigin::Boolean
            } else {
                CondOrigin::NonBoolean(start)
            };
            let zero_sym = self.interner.intern("0")?;
            let zero_expr = Expr::Literal {
                atom: ValueAtom::Integer(zero_sym),
                span: start,
            };
            Ok((
                Condition::Relation {
                    subject,
                    op: RelOp::Ne,
                    rhs: AbbrevRhs::Leaf {
                        negated: NegationMode::Positive,
                        op: None,
                        object: zero_expr,
                        span: start,
                    },
                    span: start,
                },
                origin,
            ))
        }
    }

    /// Parses optional ANSI-85 abbreviated `AND`/`OR` relation continuations (`IF A = B OR C AND NOT > D`).
    ///
    /// # Arguments
    ///
    /// * `first` - Initial right-hand leaf.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_abbrev_tail(&mut self, first: AbbrevRhs) -> Result<AbbrevRhs> {
        let mut lhs = self.parse_abbrev_xor_chain(first, AbbrevParentOp::Initial)?;
        while self.at_word("OR") && self.next_after_logic_is_abbreviated() {
            let or_span = self.current_span();
            self.advance();
            let atom = self.parse_abbrev_atom()?;
            if matches!(
                lhs,
                AbbrevRhs::Binary {
                    logic: AbbrevLogicOp::And,
                    ..
                }
            ) && abbrev_has_omitted_op(&lhs)
                && abbrev_has_omitted_op(&atom)
            {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Parentheses,
                    Some(or_span),
                    String::from("suggest parentheses around AND within OR"),
                ));
            }
            let rhs = self.parse_abbrev_xor_chain(atom, AbbrevParentOp::AfterOr)?;
            lhs = AbbrevRhs::Binary {
                logic: AbbrevLogicOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    /// Parses `XOR`-chained abbreviated relation leaves (binding tighter than `OR` and looser than `AND`).
    ///
    /// # Arguments
    ///
    /// * `first` - Initial abbreviated operand.
    /// * `parent_op` - Enclosing abbreviated logical context.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_abbrev_xor_chain(
        &mut self,
        first: AbbrevRhs,
        parent_op: AbbrevParentOp,
    ) -> Result<AbbrevRhs> {
        let mut lhs = self.parse_abbrev_and_chain(first, parent_op)?;
        while self.at_active_xor_operator() && self.next_after_logic_is_abbreviated() {
            let xor_sp = self.current_span();
            self.advance();
            self.check_cobol2023_feature("XOR logical operator", xor_sp);
            let atom = self.parse_abbrev_atom()?;
            let rhs = self.parse_abbrev_and_chain(atom, parent_op)?;
            lhs = AbbrevRhs::Binary {
                logic: AbbrevLogicOp::Xor,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    /// Parses `AND`-chained abbreviated relation leaves (binding tighter than `OR`).
    ///
    /// # Arguments
    ///
    /// * `first` - Left-hand abbreviated operand.
    /// * `parent_op` - Enclosing abbreviated logical context.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_abbrev_and_chain(
        &mut self,
        mut first: AbbrevRhs,
        parent_op: AbbrevParentOp,
    ) -> Result<AbbrevRhs> {
        while self.at_word("AND") && self.next_after_logic_is_abbreviated() {
            let and_span = self.current_span();
            self.advance();
            let rhs = self.parse_abbrev_atom()?;
            if parent_op == AbbrevParentOp::AfterOr
                && matches!(first, AbbrevRhs::Leaf { op: None, .. })
                && abbrev_has_omitted_op(&rhs)
            {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Parentheses,
                    Some(and_span),
                    String::from("suggest parentheses around OR within AND"),
                ));
            }
            first = AbbrevRhs::Binary {
                logic: AbbrevLogicOp::And,
                lhs: Box::new(first),
                rhs: Box::new(rhs),
            };
        }
        Ok(first)
    }
}
