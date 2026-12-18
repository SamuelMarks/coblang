//! Pratt expression, `DataRef` subscript/refmod, and ANSI-85 abbreviated condition parser.

#![deny(clippy::indexing_slicing)]

use coblang_common::{Dialect, Result, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};

use crate::ast::data_div::ValueAtom;
use crate::ast::proc_div::{
    AbbrevLogicOp, AbbrevRhs, BinaryOp, CallArg, ClassCheckKind, Condition, DataRef,
    DataRefModifier, Expr, FunctionCallSyntax, NegationMode, PassingMode, QualifiedName,
    RefModSpec, RelOp, SignCheckKind, SubscriptItem, TruthValue, UnaryOp,
};
use crate::parser::Parser;
use crate::parser::data::match_figurative_word;
use crate::token::{LiteralSign, StringPrefix, TokenKind};

/// Classifies whether a parsed condition node originated from a genuine boolean predicate or a bare expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CondOrigin {
    /// True boolean condition or already-diagnosed recovery node.
    Boolean,
    /// Bare non-boolean expression (`Literal`, `FunctionCall`, arithmetic, or known non-88 data item).
    NonBoolean(SourceSpan),
}

/// Tracks whether an abbreviated `AND` chain occurs at the root of a relation or after an `OR` branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbbrevParentOp {
    /// Initial abbreviated `AND` chain immediately following the relational operator.
    Initial,
    /// Abbreviated `AND` chain nested on the right-hand side of an `OR` branch.
    AfterOr,
}

impl Parser<'_> {
    /// Parses a qualified name (`base [{IN | OF} qual ...]`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_qualified_name(&mut self) -> Result<QualifiedName> {
        self.tick()?;
        let start = self.current_span();
        let (base, mut end_span) = if let Some(pair) = self.eat_any_word_or_string_sym() {
            pair
        } else {
            self.emit_syntax_error(start, "expected identifier");
            let stop_for_rparen = self.paren_depth > 0 && self.peek().kind == TokenKind::RParen;
            if !self.at_eof() && !self.at_period() && !stop_for_rparen {
                self.advance();
            }
            (self.interner.intern("__MISSING_IDENT")?, start)
        };
        let mut qualifiers = Vec::new();
        while self.consume_word("IN") || self.consume_word("OF") {
            if let Some((q, q_span, _)) = self.eat_word() {
                qualifiers.push(q);
                end_span = q_span;
            } else {
                self.emit_syntax_error(self.current_span(), "expected qualifier after `IN`/`OF`");
                break;
            }
        }
        Ok(QualifiedName {
            base,
            qualifiers,
            span: start.merge(end_span),
        })
    }

    /// Parses a [`DataRef`] (`[ADDRESS OF | LENGTH OF] base [IN/OF ...] [(subs...)] [(off:len)]`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_data_ref(&mut self) -> Result<DataRef> {
        let start = self.current_span();
        let modifier = if self.at_word("ADDRESS") && self.peek_word_at(1, "OF") {
            self.advance();
            self.advance();
            DataRefModifier::AddressOf
        } else if (self.at_word("LENGTH") || self.at_word("BYTE-LENGTH") || self.at_word("SIZE"))
            && self.peek_word_at(1, "OF")
        {
            self.advance();
            self.advance();
            DataRefModifier::LengthOf
        } else {
            DataRefModifier::Plain
        };

        self.skip_separators();
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && !self.declared_data_names.contains(&sym)
        {
            let up = self.kw_str(sym);
            if up == "COL" && !self.col_is_custom_register() {
                let sp = self.current_span();
                self.emit_syntax_error(sp, "syntax error, unexpected COL");
                self.advance();
                let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
                return Ok(DataRef {
                    modifier,
                    name: QualifiedName {
                        base: dummy,
                        qualifiers: Vec::new(),
                        span: sp,
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: start.merge(sp),
                });
            }
            if matches!(
                up,
                "DEBUG-NAME"
                    | "DEBUG-LINE"
                    | "DEBUG-CONTENTS"
                    | "DEBUG-SUB-1"
                    | "DEBUG-SUB-2"
                    | "DEBUG-SUB-3"
            ) && self.dialect.explicit_reserved_words.contains(up)
            {
                let sp = self.current_span();
                let up_owned = up.to_owned();
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(sp),
                    format!("'{up_owned}' is a reserved word, but isn't supported"),
                ));
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(sp),
                    format!("'{up_owned}' cannot be used here"),
                ));
                self.advance();
                let dummy = self.interner.intern("__INVALID_RESERVED_TARGET")?;
                return Ok(DataRef {
                    modifier,
                    name: QualifiedName {
                        base: dummy,
                        qualifiers: Vec::new(),
                        span: sp,
                    },
                    subscripts: Vec::new(),
                    refmod: None,
                    span: start.merge(sp),
                });
            }
        }
        let name = self.parse_qualified_name()?;
        let mut subscripts = Vec::new();
        let mut refmod = None;
        let mut end_span = if !self.preceded_by_separator() && self.peek().kind == TokenKind::LParen
        {
            self.parse_data_ref_parens(&mut subscripts, &mut refmod)?
        } else {
            name.span
        };

        if refmod.is_none()
            && !self.preceded_by_separator()
            && self.peek().kind == TokenKind::LParen
        {
            let rm = self.parse_explicit_refmod()?;
            end_span = rm.span;
            refmod = Some(rm);
        }

        Ok(DataRef {
            modifier,
            name,
            subscripts,
            refmod,
            span: start.merge(end_span),
        })
    }

    /// Parses the first `(...)` group after a data-name (subscripts, `ALL`, or `(offset:length)`).
    ///
    /// # Arguments
    ///
    /// * `subscripts` - Output accumulator for parsed subscript items.
    /// * `refmod` - Output slot populated when the parentheses encode `(offset:length)`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_data_ref_parens(
        &mut self,
        subscripts: &mut Vec<SubscriptItem>,
        refmod: &mut Option<RefModSpec>,
    ) -> Result<SourceSpan> {
        let paren_start = self.current_span();
        self.enter_paren();
        if self.at_word("ALL") {
            let all_sp = self.current_span();
            self.advance();
            subscripts.push(SubscriptItem::AllWildcard(all_sp));
            while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                if self.at_word("ALL") {
                    let sp = self.current_span();
                    self.advance();
                    subscripts.push(SubscriptItem::AllWildcard(sp));
                } else {
                    match self.parse_expr() {
                        Ok(e) => subscripts.push(SubscriptItem::Expr(e)),
                        Err(err) => {
                            self.paren_depth = self.paren_depth.saturating_sub(1);
                            return Err(err);
                        }
                    }
                }
            }
            Ok(self.exit_paren())
        } else if self.peek().kind == TokenKind::RParen {
            self.emit_syntax_error(paren_start, "empty subscript `()` is not permitted");
            Ok(self.exit_paren())
        } else {
            let saved_sub = self.in_subscript_parens;
            self.in_subscript_parens += 1;
            let first_expr = match self.parse_expr() {
                Ok(e) => e,
                Err(err) => {
                    self.in_subscript_parens = saved_sub;
                    self.paren_depth = self.paren_depth.saturating_sub(1);
                    return Err(err);
                }
            };
            if self.peek().kind == TokenKind::Colon {
                self.in_subscript_parens = saved_sub;
                self.advance();
                let length =
                    if self.peek().kind != TokenKind::RParen && !self.at_period() && !self.at_eof()
                    {
                        match self.parse_expr() {
                            Ok(e) => Some(Box::new(e)),
                            Err(err) => {
                                self.paren_depth = self.paren_depth.saturating_sub(1);
                                return Err(err);
                            }
                        }
                    } else {
                        None
                    };
                let end_sp = self.exit_paren();
                *refmod = Some(RefModSpec {
                    offset: Box::new(first_expr),
                    length,
                    span: paren_start.merge(end_sp),
                });
                Ok(end_sp)
            } else {
                subscripts.push(SubscriptItem::Expr(first_expr));
                while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                    if self.consume_word("ALL") {
                        subscripts.push(SubscriptItem::AllWildcard(self.current_span()));
                    } else {
                        match self.parse_expr() {
                            Ok(e) => subscripts.push(SubscriptItem::Expr(e)),
                            Err(err) => {
                                self.in_subscript_parens = saved_sub;
                                self.paren_depth = self.paren_depth.saturating_sub(1);
                                return Err(err);
                            }
                        }
                    }
                }
                self.in_subscript_parens = saved_sub;
                Ok(self.exit_paren())
            }
        }
    }

    /// Parses a trailing `(offset : [length])` reference modification slice.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_explicit_refmod(&mut self) -> Result<RefModSpec> {
        let start = self.current_span();
        self.check_era_feature(
            coblang_diag::FeatureRuleKey::ReferenceModification,
            "reference modification",
            start,
        );
        self.enter_paren();
        let offset = match self.parse_expr() {
            Ok(e) => e,
            Err(err) => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                return Err(err);
            }
        };
        if self.peek().kind == TokenKind::Colon {
            self.advance();
        } else {
            self.emit_syntax_error(
                self.current_span(),
                "expected `:` in reference modification `(offset : [length])`",
            );
        }
        let length = if self.peek().kind != TokenKind::RParen && !self.at_period() && !self.at_eof()
        {
            match self.parse_expr() {
                Ok(e) => Some(Box::new(e)),
                Err(err) => {
                    self.paren_depth = self.paren_depth.saturating_sub(1);
                    return Err(err);
                }
            }
        } else {
            None
        };
        let end = self.exit_paren();
        Ok(RefModSpec {
            offset: Box::new(offset),
            length,
            span: start.merge(end),
        })
    }

    /// Consumes `)` if present or emits a syntax error.
    pub(crate) fn consume_rparen(&mut self) -> SourceSpan {
        let sp = self.current_span();
        if self.peek().kind == TokenKind::RParen {
            self.advance();
        } else {
            self.emit_syntax_error(sp, "expected closing `)`");
        }
        sp
    }

    /// Parses an arithmetic/string/intrinsic COBOL [`Expr`] using Pratt operator precedence.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_expr_bp(0)
    }

    /// Pratt expression loop with minimum binding power `min_bp`.
    ///
    /// # Arguments
    ///
    /// * `min_bp` - Minimum infix binding power.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_expr_bp(&mut self, min_bp: u8) -> Result<Expr> {
        self.tick()?;
        self.enter_depth()?;
        let res = self.parse_expr_bp_inner(min_bp);
        self.exit_depth();
        res
    }

    /// Inner Pratt expression loop called inside [`Self::parse_expr_bp`]'s recursion guard.
    ///
    /// # Arguments
    ///
    /// * `min_bp` - Minimum infix binding power.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_expr_bp_inner(&mut self, min_bp: u8) -> Result<Expr> {
        let mut lhs = self.parse_prefix_expr()?;

        loop {
            self.skip_separators();
            if self.in_fn_arg_list > 0 && self.preceded_by_separator() {
                break;
            }
            if self.peek().kind == TokenKind::DoubleColon {
                self.advance();
                let (method, m_span) = self
                    .eat_any_word_or_string_sym()
                    .unwrap_or((lhs_dummy_sym(self)?, self.current_span()));
                let mut args = Vec::new();
                let end_sp = if self.peek().kind == TokenKind::LParen {
                    self.enter_paren();
                    while !self.at_eof()
                        && !self.at_period()
                        && self.peek().kind != TokenKind::RParen
                    {
                        match self.parse_single_call_arg(PassingMode::ByReference) {
                            Ok(arg) => args.push(arg),
                            Err(err) => {
                                self.paren_depth = self.paren_depth.saturating_sub(1);
                                return Err(err);
                            }
                        }
                    }
                    self.exit_paren()
                } else {
                    m_span
                };
                let span = lhs.span().merge(end_sp);
                lhs = Expr::InlineInvoke {
                    receiver: Box::new(lhs),
                    method,
                    args,
                    span,
                };
                continue;
            }

            if let Some((op, l_bp, r_bp)) = self.peek_infix_op() {
                if l_bp < min_bp {
                    break;
                }
                let op_span = self.current_span();
                self.advance();
                self.skip_separators();
                if self.at_eof()
                    || self.at_period()
                    || self.peek().kind == TokenKind::RParen
                    || self.current_word().is_some_and(|w| w.starts_with("END-"))
                {
                    self.emit_syntax_error(op_span, "missing right-hand operand after operator");
                    break;
                }
                let rhs = self.parse_expr_bp(r_bp)?;
                let span = lhs.span().merge(rhs.span());
                lhs = Expr::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                    span,
                };
                continue;
            }

            if 3 >= min_bp
                && let Some(shift_op) = self.peek_bit_shift_word()
            {
                self.advance();
                let rhs = self.parse_expr_bp(4)?;
                lhs = Self::build_bit_shift_expr(shift_op, lhs, rhs);
                continue;
            }

            // Handle Tight-signed numeric tokens immediately following an operand (`Y +1` / `Y -1`),
            // except at the top level of `data-name(...)` subscripts where `+10 +10` / `IN1 +3` are separate subscripts.
            if self.in_subscript_parens == 0
                && 4 >= min_bp
                && let Some(rhs) = self.try_eat_tight_signed_literal()
            {
                let span = lhs.span().merge(rhs.span());
                lhs = Expr::Binary {
                    op: BinaryOp::Add,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                    span,
                };
                continue;
            }

            break;
        }

        Ok(lhs)
    }

    /// Parses a prefix/primary [`Expr`] (`+e`, `-e`, `(e)`, `FUNCTION f(...)`, literal, or `DataRef`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_prefix_expr(&mut self) -> Result<Expr> {
        self.skip_separators();
        let start = self.current_span();
        match self.peek().kind.clone() {
            TokenKind::Plus => self.parse_unary_sign_expr(UnaryOp::Plus, start),
            TokenKind::Minus => self.parse_unary_sign_expr(UnaryOp::Minus, start),
            TokenKind::LParen => {
                let saved_fn_arg = self.in_fn_arg_list;
                self.in_fn_arg_list = 0;
                self.enter_paren();
                let inner = match self.parse_expr() {
                    Ok(e) => e,
                    Err(err) => {
                        self.in_fn_arg_list = saved_fn_arg;
                        self.paren_depth = self.paren_depth.saturating_sub(1);
                        return Err(err);
                    }
                };
                while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                    if let Err(err) = self.parse_expr() {
                        self.in_fn_arg_list = saved_fn_arg;
                        self.paren_depth = self.paren_depth.saturating_sub(1);
                        return Err(err);
                    }
                }
                self.in_fn_arg_list = saved_fn_arg;
                let _ignored = self.exit_paren();
                Ok(inner)
            }
            TokenKind::StringLit { bytes, prefix } => {
                Ok(self.parse_string_lit_expr(bytes, prefix, start))
            }
            TokenKind::IntegerLit(sym) => {
                self.advance();
                Ok(Expr::Literal {
                    atom: ValueAtom::Integer(sym),
                    span: start,
                })
            }
            TokenKind::DecimalLit {
                digits,
                scale,
                sign,
            } => {
                self.advance();
                Ok(Expr::Literal {
                    atom: ValueAtom::Decimal {
                        digits,
                        scale,
                        sign,
                    },
                    span: start,
                })
            }
            TokenKind::FloatLit(sym) => {
                self.advance();
                Ok(Expr::Literal {
                    atom: ValueAtom::Float(sym),
                    span: start,
                })
            }
            TokenKind::Word { sym, .. } => self.parse_word_expr(sym, start),
            _ => {
                self.emit_syntax_error(start, "expected expression");
                let dummy = self.interner.intern("0")?;
                let stop_for_rparen = self.paren_depth > 0 && self.peek().kind == TokenKind::RParen;
                if !self.at_eof() && !self.at_period() && !stop_for_rparen {
                    self.advance();
                }
                Ok(Expr::Literal {
                    atom: ValueAtom::Integer(dummy),
                    span: start,
                })
            }
        }
    }

    /// Parses a unary `+expr` or `-expr` prefix expression.
    ///
    /// # Arguments
    ///
    /// * `op` - Unary `+` or `-` operator.
    /// * `start` - Span of the unary sign token.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_unary_sign_expr(&mut self, op: UnaryOp, start: SourceSpan) -> Result<Expr> {
        self.advance();
        if self.at_missing_unary_operand() {
            return self.recover_missing_unary_operand(op, start);
        }
        if op != UnaryOp::BitNot && self.peek_starts_with_sign() {
            self.emit_syntax_error(start, "consecutive unary signs require parentheses");
        }
        let operand = self.parse_expr_bp(16)?;
        let span = start.merge(operand.span());
        Ok(Expr::Unary {
            op,
            operand: Box::new(operand),
            span,
        })
    }

    /// Parses a string literal expression including any `'-` continuation segments.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Initial decoded byte payload of the opening string token.
    /// * `prefix` - String literal prefix kind (`None`, `X`, `N`, `Z`, `NX`, etc.).
    /// * `start` - Opening source span of the string literal.
    fn parse_string_lit_expr(
        &mut self,
        mut bytes: Vec<u8>,
        prefix: StringPrefix,
        start: SourceSpan,
    ) -> Expr {
        self.advance();
        while self.peek().kind == TokenKind::Minus {
            if let Some(TokenKind::StringLit { bytes: more, .. }) =
                self.peek_non_sep_at(1).map(|t| &t.kind)
            {
                let extra = more.clone();
                self.advance();
                self.advance();
                bytes.extend_from_slice(&extra);
            } else {
                break;
            }
        }
        Expr::Literal {
            atom: ValueAtom::String { bytes, prefix },
            span: start,
        }
    }

    /// Parses an expression starting with a `Word` token (`FUNCTION`, `ALL`, figurative constant, bare UDF/intrinsic, or `DataRef`).
    ///
    /// # Arguments
    ///
    /// * `sym` - Interned symbol ID of the word.
    /// * `start` - Opening span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_word_expr(
        &mut self,
        sym: coblang_common::SymbolId,
        start: SourceSpan,
    ) -> Result<Expr> {
        let w = if self.declared_data_names.contains(&sym) {
            self.sym_str(sym)
        } else {
            self.kw_str(sym)
        };
        if w == "FUNCTION" && !self.declared_data_names.contains(&sym) {
            return self.parse_explicit_function_call(start);
        }
        if w == "B-NOT" && !self.declared_data_names.contains(&sym) {
            return self.parse_unary_sign_expr(UnaryOp::BitNot, start);
        }
        if w == "ALL" {
            let atom = self.parse_all_figurative_atom();
            return Ok(Expr::Literal {
                atom,
                span: start.merge(self.current_span()),
            });
        }
        if let Some(fig) = match_figurative_word(w) {
            self.advance();
            return Ok(Expr::Literal {
                atom: ValueAtom::Figurative(fig),
                span: start,
            });
        }
        if !self.declared_data_names.contains(&sym)
            && matches!(w, "LENGTH" | "BYTE-LENGTH" | "SIZE")
            && self.starts_length_of_expr(w)
        {
            return self.parse_length_of_expr(w == "BYTE-LENGTH", start);
        }
        if self.is_active_bare_function(sym)
            && !self.peek_word_at(1, "IN")
            && !self.peek_word_at(1, "OF")
        {
            return self.parse_bare_function_call(sym, start);
        }
        Ok(Expr::Data(self.parse_data_ref()?))
    }

    /// Returns `true` when the current `LENGTH` / `BYTE-LENGTH` / `SIZE` word introduces a length-of expression.
    ///
    /// # Arguments
    ///
    /// * `kw` - Uppercase keyword (`"LENGTH"`, `"BYTE-LENGTH"`, or `"SIZE"`).
    #[must_use]
    fn starts_length_of_expr(&self, kw: &str) -> bool {
        if self.peek_word_at(1, "OF") {
            return true;
        }
        if kw == "SIZE" {
            return false;
        }
        match self.peek_non_sep_at(1).map(|t| &t.kind) {
            Some(TokenKind::StringLit { .. }) => true,
            Some(TokenKind::Word {
                sym: next_sym,
                role,
                ..
            }) => {
                self.declared_data_names.contains(next_sym)
                    || *role == crate::token::WordRole::ContextSoftWord
            }
            _ => false,
        }
    }

    /// Parses `LENGTH [OF] {literal | data-ref}` / `BYTE-LENGTH [OF] ...` / `SIZE OF ...`.
    ///
    /// # Arguments
    ///
    /// * `is_byte_len` - `true` for `BYTE-LENGTH`, `false` for `LENGTH` / `SIZE`.
    /// * `start` - Opening span of the `LENGTH` / `BYTE-LENGTH` / `SIZE` keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_length_of_expr(&mut self, is_byte_len: bool, start: SourceSpan) -> Result<Expr> {
        self.advance();
        let _ignored = self.consume_word("OF");
        if let TokenKind::StringLit { bytes, prefix } = &self.peek().kind {
            let lit_span = self.current_span();
            let byte_count = bytes.len();
            let unit_len = if !is_byte_len
                && matches!(
                    prefix,
                    StringPrefix::NationalN | StringPrefix::NationalHexNX
                ) {
                byte_count / 2
            } else {
                byte_count
            };
            self.advance();
            let sz_sym = self.interner.intern(&unit_len.to_string())?;
            return Ok(Expr::Literal {
                atom: ValueAtom::Integer(sz_sym),
                span: start.merge(lit_span),
            });
        }
        let mut dref = self.parse_data_ref()?;
        dref.modifier = DataRefModifier::LengthOf;
        dref.span = start.merge(dref.span);
        Ok(Expr::Data(dref))
    }

    /// Returns `true` when `sym` is an imported bare UDF/intrinsic not shadowed by a `DATA DIVISION` entry.
    ///
    /// # Arguments
    ///
    /// * `sym` - Candidate word symbol.
    #[must_use]
    pub(super) fn is_active_bare_function(&self, sym: coblang_common::SymbolId) -> bool {
        if self.declared_data_names.contains(&sym) {
            return false;
        }
        if self.bare_functions.contains(&sym) {
            return true;
        }
        let w = self.sym_str(sym);
        (self.bare_all_intrinsics == crate::parser::BareAllIntrinsics::Enabled
            || self.dialect.is_bare_intrinsic_imported(w))
            && is_known_intrinsic_name(w)
            && self.dialect.is_intrinsic_enabled(w)
    }

    /// Parses a bare `REPOSITORY` / `-fintrinsics=` function invocation (`name [(args...)] [(off:len)]`).
    ///
    /// # Arguments
    ///
    /// * `name` - Resolved function symbol.
    /// * `start` - Opening span of `name`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_bare_function_call(
        &mut self,
        name: coblang_common::SymbolId,
        start: SourceSpan,
    ) -> Result<Expr> {
        self.advance();
        self.finish_function_call_tail(name, FunctionCallSyntax::BareRepository, start, start)
    }

    /// Parses `FUNCTION name [( [arg ...] )] [(off:len)]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Span of the `FUNCTION` keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_explicit_function_call(&mut self, start: SourceSpan) -> Result<Expr> {
        self.advance();
        let (name, end_span, _) = if let Some(triple) = self.eat_word() {
            triple
        } else {
            self.emit_syntax_error(start, "expected function name after `FUNCTION`");
            (
                self.interner.intern("__MISSING_FN")?,
                start,
                coblang_pp::MarginZone::AreaB,
            )
        };
        self.finish_function_call_tail(name, FunctionCallSyntax::ExplicitKeyword, start, end_span)
    }

    /// Parses optional `(args...)` and optional `(off:len)` suffix for a function call.
    ///
    /// # Arguments
    ///
    /// * `name` - Function symbol.
    /// * `syntax` - `ExplicitKeyword` vs `BareRepository`.
    /// * `start` - Opening span of the call expression.
    /// * `name_end` - Ending span of the function identifier.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn finish_function_call_tail(
        &mut self,
        name: coblang_common::SymbolId,
        syntax: FunctionCallSyntax,
        start: SourceSpan,
        mut name_end: SourceSpan,
    ) -> Result<Expr> {
        let mut args = Vec::new();
        if !self.preceded_by_separator()
            && self.peek().kind == TokenKind::LParen
            && !self.lparen_has_top_level_colon()
        {
            self.enter_paren();
            self.in_fn_arg_list = self.in_fn_arg_list.saturating_add(1);
            while !self.at_eof() && !self.at_period() && self.peek().kind != TokenKind::RParen {
                if self.sym_str(name).eq_ignore_ascii_case("FIND-STRING")
                    && self.at_word_pair("START", "AFTER")
                {
                    self.advance();
                }
                if self.at_word("ALL") {
                    let sp = self.current_span();
                    self.advance();
                    args.push(SubscriptItem::AllWildcard(sp));
                } else {
                    match self.parse_expr() {
                        Ok(e) => args.push(SubscriptItem::Expr(e)),
                        Err(err) => {
                            self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
                            self.paren_depth = self.paren_depth.saturating_sub(1);
                            return Err(err);
                        }
                    }
                }
            }
            self.in_fn_arg_list = self.in_fn_arg_list.saturating_sub(1);
            name_end = self.exit_paren();
        }
        let refmod = if !self.preceded_by_separator() && self.peek().kind == TokenKind::LParen {
            let rm = self.parse_explicit_refmod()?;
            name_end = rm.span;
            Some(rm)
        } else {
            None
        };
        Ok(Expr::FunctionCall {
            name,
            syntax,
            args,
            refmod,
            span: start.merge(name_end),
        })
    }

    /// Returns `true` when the `(` at `tokens[self.pos]` contains a `:` at depth `1` before `)`.
    #[must_use]
    fn lparen_has_top_level_colon(&self) -> bool {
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
    fn peek_infix_op(&self) -> Option<(BinaryOp, u8, u8)> {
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
    fn peek_starts_with_sign(&self) -> bool {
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
    fn try_eat_tight_signed_literal(&mut self) -> Option<Expr> {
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
    fn parse_or_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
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
    fn at_active_xor_operator(&self) -> bool {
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
    fn parse_xor_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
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
    fn parse_and_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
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
    fn parse_not_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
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
    fn parse_primary_condition_with_origin(&mut self) -> Result<(Condition, CondOrigin)> {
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
    fn parse_post_subject_condition_with_origin(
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

    /// Parses an `OMITTED` or ISO-2014 `SPECIFIED` formal-parameter condition tail when `subject` is a [`DataRef`].
    ///
    /// # Arguments
    ///
    /// * `subject` - Tested subject [`Expr`].
    /// * `polarity` - Leading `NOT` [`NegationMode`].
    /// * `start` - Start [`SourceSpan`] of `subject`.
    fn try_parse_omitted_or_specified(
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
    fn parse_rel_op_tail_with_origin(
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
    fn fallback_condition_from_subject(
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
    fn parse_abbrev_tail(&mut self, first: AbbrevRhs) -> Result<AbbrevRhs> {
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
    fn parse_abbrev_xor_chain(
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
    fn parse_abbrev_and_chain(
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

    /// Returns `true` when unary `+` or `-` has no valid numeric operand at the cursor.
    #[must_use]
    fn at_missing_unary_operand(&self) -> bool {
        self.at_eof()
            || self.at_period()
            || self.peek().kind == TokenKind::RParen
            || matches!(
                self.current_word(),
                Some(
                    "CONTINUE"
                        | "THEN"
                        | "ELSE"
                        | "WHEN"
                        | "DISPLAY"
                        | "MOVE"
                        | "STOP"
                        | "GOBACK"
                        | "EXIT"
                )
            )
            || self.current_word().is_some_and(|w| w.starts_with("END-"))
    }

    /// Emits `invalid expression` for a dangling unary `+` or `-` without consuming the next statement.
    ///
    /// # Arguments
    ///
    /// * `op` - Unary `+` or `-` operator.
    /// * `start` - Span of the unary sign token.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn recover_missing_unary_operand(&mut self, op: UnaryOp, start: SourceSpan) -> Result<Expr> {
        let diag_sp = self.current_span();
        self.emit_syntax_error(diag_sp, "invalid expression");
        let zero_sym = self.interner.intern("0")?;
        Ok(Expr::Unary {
            op,
            operand: Box::new(Expr::Literal {
                atom: ValueAtom::Integer(zero_sym),
                span: start,
            }),
            span: start,
        })
    }

    /// Parses one abbreviated right-hand atom (`[NOT] [rel_op] expr`).
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_abbrev_atom(&mut self) -> Result<AbbrevRhs> {
        let start = self.current_span();
        let _ignored = self.consume_word("IS");
        let raw_not = self.consume_word("NOT");
        let raw_op = self.try_eat_rel_op_without_not();
        let (negated, op) = match (raw_not, raw_op) {
            (true, Some(explicit_op)) => (NegationMode::Positive, Some(negate_rel_op(explicit_op))),
            (true, None) => (NegationMode::Negated, None),
            (false, other) => (NegationMode::Positive, other),
        };
        let object = self.parse_expr()?;
        let span = start.merge(object.span());
        Ok(AbbrevRhs::Leaf {
            negated,
            op,
            object,
            span,
        })
    }

    /// Looks ahead past `AND`/`OR` to determine whether the following clause is an abbreviated relation.
    #[must_use]
    fn next_after_logic_is_abbreviated(&self) -> bool {
        let mut idx = self.pos + 1;
        while self
            .tokens
            .get(idx)
            .is_some_and(|t| matches!(t.kind, TokenKind::Comma | TokenKind::Semicolon))
        {
            idx += 1;
        }
        if self.word_at_raw(idx) == Some("IS") {
            idx += 1;
        }
        if self.word_at_raw(idx) == Some("NOT") {
            idx += 1;
        }
        // Case 1: Explicit relational operator immediately after `AND`/`OR [NOT]` (`OR > D`, `AND NOT = E`).
        if self.starts_rel_op_at_raw(idx) {
            return true;
        }
        // If `(` follows `AND`/`OR [NOT]`, treat as full parenthesized condition unless followed by nothing relational.
        if self
            .tokens
            .get(idx)
            .is_some_and(|t| t.kind == TokenKind::LParen)
        {
            return false;
        }
        if matches!(self.word_at_raw(idx), Some("TRUE" | "FALSE")) {
            return false;
        }
        // Scan past one simple expression candidate and check if a full condition operator follows it!
        let Some(after_expr) = self.scan_past_expr_at_raw(idx) else {
            return false;
        };
        !self.starts_condition_predicate_at_raw(after_expr)
    }

    /// Scans past a primary/arithmetic expression starting at `start_idx` for lookahead only.
    ///
    /// # Arguments
    ///
    /// * `start_idx` - Starting token index.
    #[must_use]
    fn scan_past_expr_at_raw(&self, start_idx: usize) -> Option<usize> {
        let tok = self
            .tokens
            .get(start_idx)
            .unwrap_or(&crate::parser::SENTINEL_EOF);
        if let TokenKind::Word { sym, .. } = tok.kind
            && is_condition_terminator(Some(self.sym_str(sym)))
        {
            return None;
        }
        let mut idx = start_idx;
        if matches!(tok.kind, TokenKind::Plus | TokenKind::Minus) {
            idx += 1;
        }
        let mut depth = 0_u32;
        let mut consumed = false;
        while let Some(t) = self.tokens.get(idx) {
            match t.kind {
                TokenKind::LParen => {
                    depth += 1;
                    consumed = true;
                    idx += 1;
                }
                TokenKind::RParen => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    idx += 1;
                }
                TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::StarStar
                | TokenKind::Ampersand
                | TokenKind::Colon
                | TokenKind::DoubleColon => {
                    if !consumed {
                        break;
                    }
                    idx += 1;
                }
                TokenKind::StringLit { .. }
                | TokenKind::IntegerLit(_)
                | TokenKind::DecimalLit { .. }
                | TokenKind::FloatLit(_) => {
                    consumed = true;
                    idx += 1;
                }
                TokenKind::Word { sym, .. } => {
                    let w = self.sym_str(sym);
                    if depth == 0
                        && consumed
                        && !matches!(w, "IN" | "OF")
                        && !matches!(
                            self.word_at_raw(idx.saturating_sub(1)),
                            Some("IN" | "OF" | "FUNCTION" | "ALL" | "LENGTH" | "ADDRESS")
                        )
                    {
                        break;
                    }
                    consumed = true;
                    idx += 1;
                }
                TokenKind::Comma | TokenKind::Semicolon => {
                    if depth == 0 {
                        break;
                    }
                    idx += 1;
                }
                _ => break,
            }
        }
        consumed.then_some(idx)
    }

    /// Checks whether `tokens[idx..]` begins a relational, `IS`, `NOT`, class, sign, or `OMITTED` predicate.
    ///
    /// # Arguments
    ///
    /// * `idx` - Token index immediately after a candidate subject expression.
    #[must_use]
    fn starts_condition_predicate_at_raw(&self, idx: usize) -> bool {
        if self.starts_rel_op_at_raw(idx) {
            return true;
        }
        matches!(
            self.word_at_raw(idx),
            Some(
                "IS" | "NOT"
                    | "NUMERIC"
                    | "ALPHABETIC"
                    | "ALPHABETIC-LOWER"
                    | "ALPHABETIC-UPPER"
                    | "POSITIVE"
                    | "NEGATIVE"
                    | "ZERO"
                    | "ZEROS"
                    | "ZEROES"
                    | "OMITTED"
                    | "SPECIFIED"
            )
        )
    }

    /// Checks whether `tokens[idx]` starts a relational operator (`=`, `<`, `>`, `EQUAL`, `GREATER`, `LESS`).
    ///
    /// # Arguments
    ///
    /// * `idx` - Raw token index.
    #[must_use]
    fn starts_rel_op_at_raw(&self, idx: usize) -> bool {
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
                matches!(w, "EQUAL" | "EQUALS" | "GREATER" | "LESS")
                    || (self.dialect.base_dialect.is_pre_cobol85()
                        && matches!(w, "EXCEEDS" | "UNEQUAL"))
            }
            _ => false,
        }
    }

    /// Returns the uppercase word at raw token index `idx`, if it is a `Word`.
    ///
    /// # Arguments
    ///
    /// * `idx` - Raw token index.
    #[must_use]
    fn word_at_raw(&self, idx: usize) -> Option<&str> {
        let tok = self.tokens.get(idx)?;
        if let TokenKind::Word { sym, .. } = tok.kind {
            Some(self.sym_str(sym))
        } else {
            None
        }
    }

    /// Checks if the current `(` ... `)` group is a parenthesized [`Condition`] rather than an arithmetic `(expr)`.
    #[must_use]
    fn paren_contains_condition_syntax(&self) -> bool {
        let mut idx = self.pos + 1;
        let mut depth = 1_u32;
        let mut has_cond_op = false;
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
                TokenKind::Eq
                | TokenKind::Ne
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge => {
                    if depth == 1 {
                        has_cond_op = true;
                    }
                }
                TokenKind::Word { sym, .. } => {
                    if depth == 1
                        && matches!(
                            self.sym_str(sym),
                            "AND"
                                | "XOR"
                                | "OR"
                                | "NOT"
                                | "IS"
                                | "EQUAL"
                                | "EQUALS"
                                | "GREATER"
                                | "LESS"
                                | "NUMERIC"
                                | "ALPHABETIC"
                                | "ALPHABETIC-LOWER"
                                | "ALPHABETIC-UPPER"
                                | "POSITIVE"
                                | "NEGATIVE"
                                | "OMITTED"
                                | "SPECIFIED"
                                | "TRUE"
                                | "FALSE"
                        )
                    {
                        has_cond_op = true;
                    }
                }
                TokenKind::Eof | TokenKind::Period => break,
                _ => {}
            }
            idx += 1;
        }
        if has_cond_op {
            return true;
        }
        // `(COND-88)` is a condition ONLY if nothing arithmetic or relational follows `)`.
        let next_after = self.tokens.get(idx);
        !next_after.is_some_and(|t| {
            matches!(
                t.kind,
                TokenKind::Plus
                    | TokenKind::Minus
                    | TokenKind::Star
                    | TokenKind::Slash
                    | TokenKind::StarStar
                    | TokenKind::Ampersand
                    | TokenKind::Eq
                    | TokenKind::Ne
                    | TokenKind::Lt
                    | TokenKind::Le
                    | TokenKind::Gt
                    | TokenKind::Ge
            )
        }) && !self.starts_condition_predicate_at_raw(idx)
    }

    /// Consumes `POSITIVE`, `NEGATIVE`, or `ZERO`/`ZEROS`/`ZEROES` if present.
    fn try_eat_sign_keyword(&mut self) -> Option<SignCheckKind> {
        if self.consume_word("POSITIVE") {
            Some(SignCheckKind::Positive)
        } else if self.consume_word("NEGATIVE") {
            Some(SignCheckKind::Negative)
        } else if self.consume_word("ZERO")
            || self.consume_word("ZEROS")
            || self.consume_word("ZEROES")
        {
            Some(SignCheckKind::Zero)
        } else {
            None
        }
    }

    /// Checks if a binary arithmetic operator immediately follows (`IF X IS ZERO + 1` impossible, `IF X = ZERO + 1` handled).
    #[must_use]
    fn looks_like_rel_op_continuation(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash
        )
    }

    /// Consumes built-in character-class keywords (`NUMERIC`, `ALPHABETIC*`, `KANJI`).
    fn try_eat_builtin_class_keyword(&mut self) -> Option<ClassCheckKind> {
        let sp = self.current_span();
        if self.consume_word("NUMERIC") {
            Some(ClassCheckKind::Numeric)
        } else if self.consume_word("ALPHABETIC-LOWER") {
            self.reject_in_pre_cobol85("ALPHABETIC-LOWER class condition", sp);
            Some(ClassCheckKind::AlphabeticLower)
        } else if self.consume_word("ALPHABETIC-UPPER") {
            self.reject_in_pre_cobol85("ALPHABETIC-UPPER class condition", sp);
            Some(ClassCheckKind::AlphabeticUpper)
        } else if self.consume_word("ALPHABETIC") {
            Some(ClassCheckKind::Alphabetic)
        } else if self.consume_word("KANJI") || self.consume_word("DBCS") {
            Some(ClassCheckKind::Kanji)
        } else {
            None
        }
    }

    /// Consumes a relational operator (`=`, `<>`, `<`, `<=`, `>`, `>=`, `EQUAL [TO]`, `GREATER [THAN] [OR EQUAL [TO]]`, `LESS [THAN] [OR EQUAL [TO]]`).
    pub(crate) fn try_eat_rel_op_without_not(&mut self) -> Option<RelOp> {
        self.skip_separators();
        match self.peek().kind {
            TokenKind::Eq => {
                self.advance();
                return Some(RelOp::Eq);
            }
            TokenKind::Ne => {
                self.advance();
                return Some(RelOp::Ne);
            }
            TokenKind::Lt => {
                self.advance();
                return Some(RelOp::Lt);
            }
            TokenKind::Le => {
                self.advance();
                return Some(RelOp::Le);
            }
            TokenKind::Gt => {
                self.advance();
                return Some(RelOp::Gt);
            }
            TokenKind::Ge => {
                self.advance();
                return Some(RelOp::Ge);
            }
            _ => {}
        }

        if self.consume_word("EQUAL") || self.consume_word("EQUALS") {
            let _ignored = self.consume_word("TO");
            Some(RelOp::Eq)
        } else if self.dialect.base_dialect.is_pre_cobol85() && self.consume_word("EXCEEDS") {
            Some(RelOp::Gt)
        } else if self.dialect.base_dialect.is_pre_cobol85() && self.consume_word("UNEQUAL") {
            let _ignored = self.consume_word("TO");
            Some(RelOp::Ne)
        } else if self.consume_word("GREATER") {
            let _ignored = self.consume_word("THAN");
            if self.consume_word("OR") {
                let _ignored = self.consume_any_word(&["EQUAL", "EQUALS"]);
                let _ignored = self.consume_word("TO");
                Some(RelOp::Ge)
            } else {
                Some(RelOp::Gt)
            }
        } else if self.consume_word("LESS") {
            let _ignored = self.consume_word("THAN");
            if self.consume_word("OR") {
                let _ignored = self.consume_any_word(&["EQUAL", "EQUALS"]);
                let _ignored = self.consume_word("TO");
                Some(RelOp::Le)
            } else {
                Some(RelOp::Lt)
            }
        } else {
            None
        }
    }
}

/// Fallback interned symbol when a method name is missing after `::`.
///
/// # Arguments
///
/// * `parser` - Active parser.
///
/// # Errors
///
/// Propagates parser step/recursion budget and symbol interning errors.
fn lhs_dummy_sym(parser: &mut Parser<'_>) -> Result<coblang_common::SymbolId> {
    parser.interner.intern("__MISSING_METHOD")
}

/// Flips the [`NegationMode`] of the leftmost [`AbbrevRhs::Leaf`] in `rhs` so a leading
/// logical `NOT` before an unparenthesized relation binds tighter than abbreviated `AND`/`OR`.
///
/// # Arguments
///
/// * `rhs` - Abbreviated relation right-hand tree to negate on its initial leaf.
fn flip_leftmost_abbrev_leaf(rhs: &mut AbbrevRhs) {
    match rhs {
        AbbrevRhs::Leaf { negated, .. } => {
            *negated = match *negated {
                NegationMode::Positive => NegationMode::Negated,
                NegationMode::Negated => NegationMode::Positive,
            };
        }
        AbbrevRhs::Binary { lhs, .. } => flip_leftmost_abbrev_leaf(lhs),
    }
}

/// Negates a [`RelOp`] under `NOT <rel_op>`.
///
/// # Arguments
///
/// * `op` - Unnegated relational operator.
#[must_use]
const fn negate_rel_op(op: RelOp) -> RelOp {
    match op {
        RelOp::Eq => RelOp::Ne,
        RelOp::Ne => RelOp::Eq,
        RelOp::Lt => RelOp::Ge,
        RelOp::Ge => RelOp::Lt,
        RelOp::Gt => RelOp::Le,
        RelOp::Le => RelOp::Gt,
    }
}

/// Extracts the [`SourceSpan`] of a [`Condition`].
///
/// # Arguments
///
/// * `cond` - Condition reference.
#[must_use]
pub(crate) const fn condition_span(cond: &Condition) -> SourceSpan {
    match cond {
        Condition::ConditionRef(d) => d.span,
        Condition::Relation { span, .. }
        | Condition::ClassCheck { span, .. }
        | Condition::SignCheck { span, .. }
        | Condition::OmittedCheck { span, .. }
        | Condition::BooleanConst { span, .. }
        | Condition::Not { span, .. }
        | Condition::And { span, .. }
        | Condition::Xor { span, .. }
        | Condition::Or { span, .. } => *span,
    }
}

/// Vendor infix bit-shift operator keyword (`B-LEFT`, `B-RIGHT`, `B-SHIFT-L`, `B-SHIFT-R`, `B-SHIFT-LC`, `B-SHIFT-RC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BitShiftWordOp {
    /// Logical shift left (`B-LEFT`, `B-SHIFT-L`).
    Left,
    /// Logical shift right (`B-RIGHT`, `B-SHIFT-R`).
    Right,
    /// Circular rotate left (`B-SHIFT-LC`).
    RotateLeft,
    /// Circular rotate right (`B-SHIFT-RC`).
    RotateRight,
}

impl Parser<'_> {
    /// Inspects the current token for an infix vendor bit-shift operator keyword.
    #[must_use]
    fn peek_bit_shift_word(&self) -> Option<BitShiftWordOp> {
        match self.current_word()? {
            "B-LEFT" | "B-SHIFT-L" => Some(BitShiftWordOp::Left),
            "B-RIGHT" | "B-SHIFT-R" => Some(BitShiftWordOp::Right),
            "B-SHIFT-LC" => Some(BitShiftWordOp::RotateLeft),
            "B-SHIFT-RC" => Some(BitShiftWordOp::RotateRight),
            _ => None,
        }
    }

    /// Synthesizes a bitwise shift or circular rotate [`Expr::Binary`] for `lhs <shift_op> rhs`.
    ///
    /// # Arguments
    ///
    /// * `shift_op` - Parsed [`BitShiftWordOp`].
    /// * `lhs` - Left-hand integer operand.
    /// * `rhs` - Right-hand bit count operand.
    #[must_use]
    fn build_bit_shift_expr(shift_op: BitShiftWordOp, lhs: Expr, rhs: Expr) -> Expr {
        let span = lhs.span().merge(rhs.span());
        let op = match shift_op {
            BitShiftWordOp::Left => BinaryOp::BitShiftLeft,
            BitShiftWordOp::Right => BinaryOp::BitShiftRight,
            BitShiftWordOp::RotateLeft => BinaryOp::BitRotateLeft,
            BitShiftWordOp::RotateRight => BinaryOp::BitRotateRight,
        };
        Expr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
            span,
        }
    }
}

/// Checks whether `w` terminates a COBOL condition.
///
/// # Arguments
///
/// * `w` - Candidate uppercase word.
#[must_use]
fn is_condition_terminator(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "THEN"
                | "ELSE"
                | "END-IF"
                | "END-PERFORM"
                | "END-EVALUATE"
                | "END-SEARCH"
                | "WHEN"
                | "ALSO"
                | "MOVE"
                | "DISPLAY"
                | "COMPUTE"
                | "ADD"
                | "SUBTRACT"
                | "MULTIPLY"
                | "DIVIDE"
                | "PERFORM"
                | "GO"
                | "GOBACK"
                | "STOP"
                | "EXIT"
                | "SET"
                | "CALL"
                | "CONTINUE"
                | "NEXT"
        )
    )
}

/// Returns `true` when `name` is a known ISO 2023 or `GnuCOBOL` intrinsic function name.
///
/// # Arguments
///
/// * `name` - Canonical uppercase identifier.
#[must_use]
fn is_known_intrinsic_name(name: &str) -> bool {
    is_known_intrinsic_a_to_l(name) || is_known_intrinsic_m_to_z(name)
}

/// Checks ISO/dialect intrinsic names beginning with `A`..`L`.
///
/// # Arguments
///
/// * `name` - Canonical uppercase identifier.
#[must_use]
fn is_known_intrinsic_a_to_l(name: &str) -> bool {
    matches!(
        name,
        "ABS"
            | "ACOS"
            | "ANNUITY"
            | "ASIN"
            | "ATAN"
            | "BASECONVERT"
            | "BIT-OF"
            | "BIT-TO-CHAR"
            | "BOOLEAN-OF-INTEGER"
            | "BYTE-LENGTH"
            | "CHAR"
            | "CHAR-NATIONAL"
            | "COMBINED-DATETIME"
            | "CONCAT"
            | "CONCATENATE"
            | "CONTENT-LENGTH"
            | "CONTENT-OF"
            | "CONVERT"
            | "COS"
            | "CURRENCY-SYMBOL"
            | "CURRENT-DATE"
            | "DATE-OF-INTEGER"
            | "DATE-TO-YYYYMMDD"
            | "DAY-OF-INTEGER"
            | "DAY-TO-YYYYDDD"
            | "DISPLAY-OF"
            | "E"
            | "EXCEPTION-FILE"
            | "EXCEPTION-FILE-N"
            | "EXCEPTION-LOCATION"
            | "EXCEPTION-LOCATION-N"
            | "EXCEPTION-STATEMENT"
            | "EXCEPTION-STATUS"
            | "EXP"
            | "EXP10"
            | "FACTORIAL"
            | "FIND-STRING"
            | "FORMATTED-CURRENT-DATE"
            | "FORMATTED-DATE"
            | "FORMATTED-DATETIME"
            | "FORMATTED-TIME"
            | "FRACTION-PART"
            | "HEX-OF"
            | "HEX-TO-CHAR"
            | "HIGHEST-ALGEBRAIC"
            | "INTEGER"
            | "INTEGER-OF-BOOLEAN"
            | "INTEGER-OF-DATE"
            | "INTEGER-OF-DAY"
            | "INTEGER-OF-FORMATTED-DATE"
            | "INTEGER-PART"
            | "LENGTH"
            | "LENGTH-AN"
            | "LOCALE-COMPARE"
            | "LOCALE-DATE"
            | "LOCALE-TIME"
            | "LOCALE-TIME-FROM-SECONDS"
            | "LOG"
            | "LOG10"
            | "LOWER-CASE"
            | "LOWEST-ALGEBRAIC"
    )
}

/// Checks ISO/dialect intrinsic names beginning with `M`..`Z`.
///
/// # Arguments
///
/// * `name` - Canonical uppercase identifier.
#[must_use]
fn is_known_intrinsic_m_to_z(name: &str) -> bool {
    matches!(
        name,
        "MAX"
            | "MEAN"
            | "MEDIAN"
            | "MIDRANGE"
            | "MIN"
            | "MOD"
            | "MODULE-CALLER-ID"
            | "MODULE-DATE"
            | "MODULE-FORMATTED-DATE"
            | "MODULE-ID"
            | "MODULE-NAME"
            | "MODULE-PATH"
            | "MODULE-SOURCE"
            | "MODULE-TIME"
            | "MONETARY-DECIMAL-POINT"
            | "MONETARY-THOUSANDS-SEPARATOR"
            | "NATIONAL-OF"
            | "NUMERIC-DECIMAL-POINT"
            | "NUMERIC-THOUSANDS-SEPARATOR"
            | "NUMVAL"
            | "NUMVAL-C"
            | "NUMVAL-F"
            | "ORD"
            | "ORD-MAX"
            | "ORD-MIN"
            | "PI"
            | "PRESENT-VALUE"
            | "RANDOM"
            | "RANGE"
            | "REM"
            | "REVERSE"
            | "SECONDS-FROM-FORMATTED-TIME"
            | "SECONDS-PAST-MIDNIGHT"
            | "SIGN"
            | "SIN"
            | "SMALLEST-ALGEBRAIC"
            | "SQRT"
            | "STANDARD-COMPARE"
            | "STANDARD-DEVIATION"
            | "STORED-CHAR-LENGTH"
            | "SUBSTITUTE"
            | "SUBSTITUTE-CASE"
            | "SUM"
            | "TAN"
            | "TEST-DATE-YYYYMMDD"
            | "TEST-DAY-YYYYDDD"
            | "TEST-FORMATTED-DATETIME"
            | "TEST-NUMVAL"
            | "TEST-NUMVAL-C"
            | "TEST-NUMVAL-F"
            | "TRIM"
            | "ULENGTH"
            | "UPOS"
            | "UPPER-CASE"
            | "USUBSTR"
            | "USUPPLEMENTARY"
            | "UUID4"
            | "UVALID"
            | "UWIDTH"
            | "VARIANCE"
            | "WHEN-COMPILED"
            | "YEAR-TO-YYYY"
    )
}

/// Returns `true` when the trailing leaf of `rhs` omits an explicit relational operator (`op.is_none()`).
///
/// # Arguments
///
/// * `rhs` - Abbreviated relation right-hand subtree.
#[must_use]
fn abbrev_has_omitted_op(rhs: &AbbrevRhs) -> bool {
    match rhs {
        AbbrevRhs::Leaf { op, .. } => op.is_none(),
        AbbrevRhs::Binary { rhs: inner, .. } => abbrev_has_omitted_op(inner),
    }
}

/// Returns `true` when `expr` syntactically forms an ISO-2002 boolean bit-string expression
/// (`B"..."` / `BX"..."` literal, `B-NOT`, or `B-AND` / `B-OR` / `B-XOR`).
///
/// # Arguments
///
/// * `expr` - Candidate AST [`Expr`].
#[must_use]
const fn is_boolean_bit_ast_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Literal {
            atom: ValueAtom::String {
                prefix: StringPrefix::BitB | StringPrefix::BitHexBX,
                ..
            },
            ..
        } | Expr::Unary {
            op: UnaryOp::BitNot,
            ..
        } | Expr::Binary {
            op: BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor,
            ..
        }
    )
}
