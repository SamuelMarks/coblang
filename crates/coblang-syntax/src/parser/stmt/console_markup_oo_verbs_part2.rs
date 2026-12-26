//! Cohesive `console_markup_oo_verbs_part2` submodule for `stmt`.

use crate::ast::proc_div::{PerformControl, Stmt};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan};

impl Parser<'_> {
    /// Substitutes bound actual argument tokens into `tpl_tokens` and parses the resulting statements.
    ///
    /// # Arguments
    ///
    /// * `tpl_tokens` - Macro body token template ending in `TokenKind::Eof`.
    /// * `bindings` - Formal parameter [`coblang_common::SymbolId`] -> actual argument tokens map.
    /// * `full_span` - Enclosing macro invocation span.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_substituted_macro_tokens(
        &mut self,
        tpl_tokens: &[crate::token::Token],
        bindings: &std::collections::BTreeMap<coblang_common::SymbolId, Vec<crate::token::Token>>,
        full_span: SourceSpan,
    ) -> Result<Stmt> {
        let mut expanded = Vec::with_capacity(tpl_tokens.len() + 4);
        for tok in tpl_tokens {
            if let TokenKind::Word { sym, .. } = tok.kind
                && let Some(rep) = bindings.get(&sym)
            {
                for mut rtok in rep.iter().cloned() {
                    rtok.span = full_span;
                    expanded.push(rtok);
                }
            } else {
                let mut ctok = tok.clone();
                ctok.span = full_span;
                expanded.push(ctok);
            }
        }
        let mut sub = Parser {
            tokens: &expanded,
            pos: 0,
            eof_span: full_span,
            dialect: self.dialect,
            interner: self.interner,
            sink: self.sink,
            steps: self.steps,
            max_steps: self.max_steps,
            depth: self.depth,
            max_depth: self.max_depth,
            paren_depth: 0,
            in_fn_arg_list: 0,
            in_subscript_parens: 0,
            inline_perform_depth: self.inline_perform_depth,
            declared_typedef_names: self.declared_typedef_names.clone(),
            declared_classes: self.declared_classes.clone(),
            bare_functions: self.bare_functions.clone(),
            repo_user_functions: self.repo_user_functions.clone(),
            open_program_names: self.open_program_names.clone(),
            bare_all_intrinsics: self.bare_all_intrinsics,
            declared_data_names: self.declared_data_names.clone(),
            condition_names: self.condition_names.clone(),
            non_cond_data_names: self.non_cond_data_names.clone(),
            call_conventions: self.call_conventions.clone(),
            options_entry_conv: self.options_entry_conv,
            level_78_ints: self.level_78_ints.clone(),
            data_item_sizes: self.data_item_sizes.clone(),
            synth_ws_entries: Vec::new(),
            root_line_map: self.root_line_map,
            handle_items: self.handle_items.clone(),
            defined_macro_verbs: self.defined_macro_verbs.clone(),
            word_directives: self.word_directives.clone(),
        };
        let mut stmts = Vec::new();
        while !sub.at_eof() {
            if sub.consume_period() {
                continue;
            }
            let before = sub.pos;
            if let Some(s) = sub.parse_one_stmt()? {
                stmts.push(s);
            }
            if sub.pos == before {
                sub.advance();
            }
        }
        self.steps = sub.steps;
        self.synth_ws_entries.extend(sub.synth_ws_entries);
        if stmts.len() > 1 {
            Ok(Stmt::PerformInline {
                control: PerformControl::Once,
                body: stmts,
                span: full_span,
            })
        } else if let Some(only) = stmts.pop() {
            Ok(only)
        } else {
            Ok(Stmt::Continue {
                after_seconds: None,
                span: full_span,
            })
        }
    }

    /// Captures the token slice forming one actual argument (`literal` or `ident [(sub...)] [{OF|IN} qual...]`) in a macro-verb call.
    pub(super) fn capture_macro_actual_arg_tokens(&mut self) -> Vec<crate::token::Token> {
        let mut out = Vec::new();
        if self.at_end_or_period() || self.peek().kind == TokenKind::RParen {
            return out;
        }
        if matches!(self.peek().kind, TokenKind::Plus | TokenKind::Minus) {
            out.push(self.peek().clone());
            self.advance();
        }
        out.push(self.peek().clone());
        self.advance();
        while matches!(self.current_word(), Some("IN" | "OF")) {
            out.push(self.peek().clone());
            self.advance();
            if !self.at_end_or_period() {
                out.push(self.peek().clone());
                self.advance();
            }
        }
        if self.peek().kind == TokenKind::LParen {
            let mut depth = 0_u32;
            while !self.at_eof() {
                let k = self.peek().kind.clone();
                out.push(self.peek().clone());
                self.advance();
                if k == TokenKind::LParen {
                    depth = depth.saturating_add(1);
                } else if k == TokenKind::RParen {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
            }
        }
        out
    }
}
