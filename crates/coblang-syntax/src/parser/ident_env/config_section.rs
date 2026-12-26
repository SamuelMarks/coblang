//! Cohesive `config_section` submodule for `ident_env`.

use super::input_output_section::is_select_clause_keyword;
use crate::ast::{
    AccessMode, AlphabetDecl, AlphabetKind, ClassDecl, ClassRange, ConsoleMode, CurrencySignSpec,
    DecimalPointKind, DeviceMnemonicDecl, FileControlEntry, FileOrganization, InputOutputSection,
    IntrinsicImportPolicy, LocaleDecl, RepositoryParagraph, SelectOptionality, SelectSyntaxMeta,
    SpecialNamesParagraph, SwitchDecl, SymbolicCharDecl, XmlSchemaDecl,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{Result, SourceSpan, SymbolId};

impl Parser<'_> {
    /// Parses clauses inside `SPECIAL-NAMES.`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`] AST node.
    pub(super) fn parse_special_names(&mut self, sn: &mut SpecialNamesParagraph) {
        while !self.at_env_para_stop(&[
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "SPECIAL-NAMES",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ]) {
            if self.consume_period() {
                continue;
            }
            let clause_start = self.current_span();
            if self.consume_word("DECIMAL-POINT") {
                let _ignored = self.consume_word("IS");
                if self.consume_word("COMMA") {
                    sn.decimal_point = DecimalPointKind::Comma;
                }
            } else if self.consume_word("CURRENCY") {
                let _ignored = self.consume_word("SIGN");
                let _ignored = self.consume_word("IS");
                if let Some((sign_literal, _)) = self.eat_any_word_or_string_sym() {
                    let mut picture_symbol = None;
                    let mut picture_symbol_span = None;
                    let _ignored = self.consume_word("WITH");
                    if self.consume_word("PICTURE") {
                        let _ignored = self.consume_word("SYMBOL");
                        if let Some((ps, ps_sp)) = self.eat_any_word_or_string_sym() {
                            picture_symbol = Some(ps);
                            picture_symbol_span = Some(ps_sp);
                        }
                    }
                    sn.currency_signs.push(CurrencySignSpec {
                        sign_literal,
                        picture_symbol,
                        picture_symbol_span,
                        span: clause_start,
                    });
                }
            } else if self.consume_word("ALPHABET") {
                self.parse_alphabet_clause(sn, clause_start);
            } else if self.consume_word("SYMBOLIC") {
                self.parse_symbolic_chars_clause(sn, clause_start);
            } else if self.consume_word("CLASS") {
                self.parse_class_clause(sn, clause_start);
            } else if self.consume_word_pair("CRT", "STATUS") {
                let _ignored = self.consume_word("IS");
                if let Some((sym, sp, _)) = self.eat_word() {
                    sn.crt_status = Some(sym);
                    sn.crt_status_span = Some(sp);
                }
            } else if self.consume_word("CURSOR") {
                let _ignored = self.consume_word("IS");
                if let Some((sym, sp, _)) = self.eat_word() {
                    sn.cursor = Some(sym);
                    sn.cursor_span = Some(sp);
                }
            } else if self.consume_word("CONSOLE") {
                let _ignored = self.consume_word("IS");
                if self.consume_word("CRT") {
                    sn.console_mode = ConsoleMode::ConsoleIsCrt;
                }
            } else if self.consume_word("LOCALE") {
                if let Some((mnemonic, _, _)) = self.eat_word() {
                    let _ignored = self.consume_word("IS");
                    if let Some((locale_name, _)) = self.eat_any_word_or_string_sym() {
                        sn.locales.push(LocaleDecl {
                            mnemonic,
                            locale_name,
                            span: clause_start,
                        });
                    }
                }
            } else if self.consume_word("XML-SCHEMA") {
                if let Some((mnemonic, _, _)) = self.eat_word() {
                    let _ignored = self.consume_word("IS");
                    if let Some((target, _)) = self.eat_any_word_or_string_sym() {
                        sn.xml_schemas.push(XmlSchemaDecl {
                            mnemonic,
                            target,
                            span: clause_start,
                        });
                    }
                }
            } else if self.consume_word("CALL-CONVENTION") {
                let _ignored = self.eat_u32_lit();
                let _ignored = self.consume_word("IS");
                if let Some((mn, _, _)) = self.eat_word() {
                    self.call_conventions.insert(mn);
                }
            } else if let Some((sys_sym, _, _)) = self.eat_word() {
                self.parse_switch_or_device_clause(sn, sys_sym, clause_start);
            } else {
                self.advance();
            }
        }
        let _ignored = self.consume_period();
    }

    /// Parses `ALPHABET name IS {NATIVE | STANDARD-1 | STANDARD-2 | EBCDIC | custom...}`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    pub(super) fn parse_alphabet_clause(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        span: SourceSpan,
    ) {
        self.reject_in_pre_cobol85("ALPHABET keyword in SPECIAL-NAMES", span);
        let Some((name, _, _)) = self.eat_word() else {
            return;
        };
        self.parse_alphabet_clause_with_name(sn, name, span);
    }

    /// Parses `[FOR NATIONAL|ALPHANUMERIC] IS {NATIVE | STANDARD-1 | STANDARD-2 | EBCDIC | custom...}` for `name`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `name` - Alphabet identifier symbol.
    /// * `span` - Clause start span.
    pub(super) fn parse_alphabet_clause_with_name(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        name: SymbolId,
        span: SourceSpan,
    ) {
        let _ignored = self.consume_word("FOR");
        let domain = if self.consume_word("NATIONAL") {
            crate::ast::AlphabetDomain::National
        } else {
            let _ignored = self.consume_word("ALPHANUMERIC");
            crate::ast::AlphabetDomain::Alphanumeric
        };
        let _ignored = self.consume_word("IS");
        let mut mismatched_literal_span = None;
        let kind = if self.consume_word("NATIVE") {
            AlphabetKind::Native
        } else if self.consume_any_word(&["STANDARD-1", "ASCII"]) {
            AlphabetKind::Standard1
        } else if self.consume_word("STANDARD-2") {
            AlphabetKind::Standard2
        } else if self.consume_word("EBCDIC") {
            AlphabetKind::Ebcdic
        } else {
            let mut specs = Vec::new();
            while !self.at_env_clause_end(&[
                "ALPHABET",
                "SYMBOLIC",
                "CLASS",
                "CURRENCY",
                "DECIMAL-POINT",
                "CRT",
                "CURSOR",
                "CONSOLE",
                "SOURCE-COMPUTER",
                "OBJECT-COMPUTER",
                "SPECIAL-NAMES",
                "REPOSITORY",
                "INPUT-OUTPUT",
                "FILE-CONTROL",
                "I-O-CONTROL",
                "SELECT",
            ]) {
                if self.peek_word_str_at(1) == Some("IS") {
                    break;
                }
                self.skip_separators();
                let tok = self.peek();
                if let TokenKind::StringLit { prefix, .. } = tok.kind {
                    let is_nat_lit = matches!(
                        prefix,
                        crate::token::StringPrefix::NationalN
                            | crate::token::StringPrefix::NationalHexNX
                    );
                    let mismatch = match domain {
                        crate::ast::AlphabetDomain::Alphanumeric => is_nat_lit,
                        crate::ast::AlphabetDomain::National => !is_nat_lit,
                    };
                    if mismatch && mismatched_literal_span.is_none() {
                        mismatched_literal_span = Some(tok.span);
                    }
                }
                if let Some(atom) = self.eat_special_names_atom() {
                    specs.push(atom);
                } else {
                    self.advance();
                }
            }
            AlphabetKind::Custom(specs)
        };
        sn.alphabets.push(AlphabetDecl {
            name,
            domain,
            mismatched_literal_span,
            kind,
            span,
        });
    }

    /// Parses `SYMBOLIC [CHARACTERS | CONSTANT] ...`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    pub(super) fn parse_symbolic_chars_clause(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        span: SourceSpan,
    ) {
        /// Keywords terminating a `SYMBOLIC CHARACTERS` clause inside `SPECIAL-NAMES`.
        const STOP_WORDS: &[&str] = &[
            "CLASS",
            "ALPHABET",
            "SYMBOLIC",
            "CURRENCY",
            "DECIMAL-POINT",
            "CRT",
            "CURSOR",
            "CONSOLE",
            "LOCALE",
            "XML-SCHEMA",
            "CALL-CONVENTION",
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ];
        if self.consume_word("CONSTANT") {
            self.parse_symbolic_constant_clause(sn, span);
            return;
        }
        let _ignored = self.consume_any_word(&["CHARACTERS", "CHARACTER"]);
        let mut unsealed_start = sn.symbolic_chars.len();
        let mut pushed_any = false;
        while !self.at_end_or_period() && !self.at_env_clause_end(STOP_WORDS) {
            if let Some(w) = self.current_word()
                && (w.starts_with("SWITCH")
                    || w.starts_with("UPSI")
                    || (matches!(self.peek_word_str_at(1), Some("IS" | "ON" | "OFF"))
                        && !matches!(
                            self.peek_non_sep_at(2).map(|t| &t.kind),
                            Some(TokenKind::IntegerLit(_))
                        )))
            {
                break;
            }
            let mut names = Vec::new();
            while !self.at_end_or_period()
                && !self.at_env_clause_end(STOP_WORDS)
                && !matches!(self.current_word(), Some("IS" | "ARE" | "IN"))
                && let Some((nm, _, _)) = self.eat_word()
            {
                names.push(nm);
            }
            let _ignored = self.consume_any_word(&["IS", "ARE"]);
            let mut ordinals = Vec::new();
            while let TokenKind::IntegerLit(ord) = self.peek().kind {
                self.advance();
                ordinals.push(ord);
            }
            let has_in = self.consume_word("IN");
            let alphabet = if has_in {
                self.eat_word().map(|t| t.0)
            } else {
                None
            };
            if names.is_empty() && ordinals.is_empty() && !has_in {
                break;
            }
            sn.symbolic_chars.push(SymbolicCharDecl {
                names,
                ordinals,
                alphabet,
                span,
            });
            pushed_any = true;
            if has_in {
                for prev in sn.symbolic_chars.iter_mut().skip(unsealed_start) {
                    if prev.alphabet.is_none() {
                        prev.alphabet = alphabet;
                    }
                }
                unsealed_start = sn.symbolic_chars.len();
            }
        }
        if !pushed_any {
            sn.symbolic_chars.push(SymbolicCharDecl {
                names: Vec::new(),
                ordinals: Vec::new(),
                alphabet: None,
                span,
            });
        }
    }

    /// Parses `SYMBOLIC CONSTANT name [IS] literal ...` (`syn_misc/0102`).
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    pub(super) fn parse_symbolic_constant_clause(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        span: SourceSpan,
    ) {
        /// Keywords terminating a `SYMBOLIC CONSTANT` clause inside `SPECIAL-NAMES`.
        const STOP_WORDS: &[&str] = &[
            "CLASS",
            "ALPHABET",
            "SYMBOLIC",
            "CURRENCY",
            "DECIMAL-POINT",
            "CRT",
            "CURSOR",
            "CONSOLE",
            "LOCALE",
            "CALL-CONVENTION",
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ];
        let mf_strict = self.dialect.base_dialect == coblang_common::Dialect::MicroFocus
            && !self.is_explicitly_relaxed();
        let iso_unconformable = !self.is_explicitly_relaxed()
            && self.dialect.base_dialect.is_standard_cobol()
            && self
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::SymbolicConstant)
                != Some(&coblang_diag::FeatureDisposition::Ok);
        let mut last_sp = span.merge(self.current_span());
        let mut emitted_mf_err = false;
        while !self.at_end_or_period() && !self.at_env_clause_end(STOP_WORDS) {
            let name_sym = match self.peek().kind {
                TokenKind::Word { sym, .. } | TokenKind::IntegerLit(sym) => {
                    self.advance();
                    sym
                }
                _ => break,
            };
            let _ignored = self.consume_word("IS");
            let val_sp = self.current_span();
            last_sp = val_sp;
            let val_atom = match self.peek().kind.clone() {
                TokenKind::IntegerLit(sym) => {
                    self.advance();
                    crate::ast::data_div::ValueAtom::Integer(sym)
                }
                TokenKind::DecimalLit {
                    digits,
                    scale,
                    sign,
                } => {
                    self.advance();
                    crate::ast::data_div::ValueAtom::Decimal {
                        digits,
                        scale,
                        sign,
                    }
                }
                TokenKind::StringLit { bytes, prefix } => {
                    self.advance();
                    if mf_strict {
                        self.emit_mf_symbolic_string_diag(val_sp, &mut emitted_mf_err);
                    }
                    crate::ast::data_div::ValueAtom::String { bytes, prefix }
                }
                _ => break,
            };
            if !mf_strict {
                self.declared_data_names.insert(name_sym);
                sn.symbolic_constants
                    .push(crate::ast::SymbolicConstantDecl {
                        name: name_sym,
                        value: val_atom,
                        span: val_sp,
                    });
            }
        }
        if mf_strict && !emitted_mf_err {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(last_sp),
                String::from("invalid SYMBOLIC clause"),
            ));
        } else if iso_unconformable {
            self.emit_iso_symbolic_constant_diag(last_sp);
        }
    }

    /// Emits Micro Focus diagnostics when a non-integer string literal appears in `SYMBOLIC CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `val_sp` - Span of the offending string literal.
    /// * `emitted_mf_err` - Tracks whether the leading `"invalid SYMBOLIC clause"` diagnostic was emitted.
    pub(super) fn emit_mf_symbolic_string_diag(
        &mut self,
        val_sp: SourceSpan,
        emitted_mf_err: &mut bool,
    ) {
        if !*emitted_mf_err {
            self.sink.emit(coblang_diag::Diagnostic::error(
                coblang_diag::DiagnosticCode::E0003Syntax,
                Some(val_sp),
                String::from("invalid SYMBOLIC clause"),
            ));
            *emitted_mf_err = true;
        }
        self.sink.emit(coblang_diag::Diagnostic::error(
            coblang_diag::DiagnosticCode::E0003Syntax,
            Some(val_sp),
            String::from("integer value expected"),
        ));
    }

    /// Emits an ISO standard non-conformance error for `SYMBOLIC CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `last_sp` - Span of the `SYMBOLIC CONSTANT` clause.
    pub(super) fn emit_iso_symbolic_constant_diag(&mut self, last_sp: SourceSpan) {
        let std_lbl = self.dialect.base_dialect.display_label();
        self.sink.emit(coblang_diag::Diagnostic::error(
            coblang_diag::DiagnosticCode::E0009DialectUnconformable,
            Some(last_sp),
            format!("SYMBOLIC CONSTANT does not conform to {std_lbl}"),
        ));
    }

    /// Parses `CLASS name IS low [THRU high] ... [IN alphabet]`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `span` - Clause start span.
    pub(super) fn parse_class_clause(&mut self, sn: &mut SpecialNamesParagraph, span: SourceSpan) {
        let Some((name, _, _)) = self.eat_word() else {
            return;
        };
        let _ignored = self.consume_word("IS");
        let mut ranges = Vec::new();
        let mut alphabet = None;
        while !self.at_env_clause_end(&[
            "CLASS",
            "ALPHABET",
            "SYMBOLIC",
            "CURRENCY",
            "DECIMAL-POINT",
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "REPOSITORY",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ]) {
            if self.consume_word("IN") {
                alphabet = self.eat_word().map(|t| t.0);
                break;
            }
            let Some(low) = self.eat_special_names_atom() else {
                break;
            };
            let high = if self.consume_any_word(&["THRU", "THROUGH"]) {
                self.eat_special_names_atom()
            } else {
                None
            };
            ranges.push(ClassRange { low, high });
        }
        self.declared_classes.insert(name);
        sn.classes.push(ClassDecl {
            name,
            ranges,
            alphabet,
            span,
        });
    }

    /// Parses a switch or device mnemonic clause starting with `sys_sym`.
    ///
    /// # Arguments
    ///
    /// * `sn` - Mutable [`SpecialNamesParagraph`].
    /// * `sys_sym` - System switch or device symbol.
    /// * `span` - Clause start span.
    pub(super) fn parse_switch_or_device_clause(
        &mut self,
        sn: &mut SpecialNamesParagraph,
        mut sys_sym: SymbolId,
        span: SourceSpan,
    ) {
        if self.at_word("IS") && self.is_keywordless_alphabet_rhs_at(1) {
            self.parse_alphabet_clause_with_name(sn, sys_sym, span);
            return;
        }
        if self.sym_str(sys_sym) == "SWITCH"
            && !matches!(self.current_word(), Some("IS" | "ON" | "OFF"))
            && let Some(tok) = self.tokens.get(self.pos).cloned()
        {
            let suffix_opt = match tok.kind {
                TokenKind::IntegerLit(next_sym) => Some(self.sym_str(next_sym).to_owned()),
                TokenKind::Word { sym: next_sym, .. } => {
                    let s = self.sym_str(next_sym);
                    let cand = format!("SWITCH {s}");
                    if s.len() == 1
                        || self.dialect.explicit_reserved_words.contains(&cand)
                        || self.dialect.base_dialect == coblang_common::Dialect::Acu
                    {
                        Some(s.to_owned())
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(suf) = suffix_opt {
                let combined = format!("SWITCH {suf}");
                self.advance();
                if let Ok(interned) = self.interner.intern(&combined) {
                    sys_sym = interned;
                }
            }
        }
        let _ignored = self.consume_word("IS");
        let mnemonic = if matches!(self.current_word(), Some("ON" | "OFF")) {
            None
        } else {
            self.eat_word().map(|t| t.0)
        };
        let mut on_condition = None;
        let mut off_condition = None;
        let mut status_clauses = Vec::new();
        while matches!(self.current_word(), Some("ON" | "OFF")) {
            let cl_sp = self.current_span();
            let is_on = self.consume_word("ON");
            if !is_on {
                let _ignored = self.consume_word("OFF");
            }
            let _ignored = self.consume_word("STATUS");
            let _ignored = self.consume_word("IS");
            let cond = self.eat_word().map(|t| t.0);
            if is_on {
                status_clauses.push((crate::ast::env_div::SwitchClauseKind::On, cl_sp));
                if let Some(c) = cond {
                    self.condition_names.insert(c);
                }
                on_condition = cond;
            } else {
                status_clauses.push((crate::ast::env_div::SwitchClauseKind::Off, cl_sp));
                if let Some(c) = cond {
                    self.condition_names.insert(c);
                }
                off_condition = cond;
            }
        }
        let sys_name = self.sym_str(sys_sym).to_owned();
        let is_switch = !status_clauses.is_empty()
            || sys_name.starts_with("SWITCH")
            || sys_name.starts_with("UPSI");
        if is_switch {
            sn.switches.push(SwitchDecl {
                system_name: sys_sym,
                mnemonic,
                on_condition,
                off_condition,
                status_clauses,
                span,
            });
        } else if let Some(mn) = mnemonic {
            sn.devices.push(DeviceMnemonicDecl {
                system_device: sys_sym,
                mnemonic: mn,
                span,
            });
        }
    }

    /// Returns `true` when token offset `offset` starts a COBOL-74 keyword-less `SPECIAL-NAMES` alphabet definition.
    ///
    /// # Arguments
    ///
    /// * `offset` - Non-separator lookahead offset (immediately following `IS`).
    #[must_use]
    pub(super) fn is_keywordless_alphabet_rhs_at(&self, offset: usize) -> bool {
        match self.peek_non_sep_at(offset).map(|t| &t.kind) {
            Some(TokenKind::StringLit { .. } | TokenKind::IntegerLit(_)) => true,
            Some(TokenKind::Word { sym, .. }) => matches!(
                self.sym_str(*sym),
                "NATIVE" | "STANDARD-1" | "STANDARD-2" | "ASCII" | "EBCDIC"
            ),
            _ => false,
        }
    }

    /// Parses `REPOSITORY.` entries (`FUNCTION ALL INTRINSIC`, `FUNCTION name`, `PROGRAM name`, `CLASS name`, `INTERFACE name`).
    ///
    /// # Arguments
    ///
    /// * `repo` - Mutable [`RepositoryParagraph`].
    pub(super) fn parse_repository(&mut self, repo: &mut RepositoryParagraph) {
        while !self.at_env_clause_end(&[
            "SOURCE-COMPUTER",
            "OBJECT-COMPUTER",
            "SPECIAL-NAMES",
            "INPUT-OUTPUT",
            "FILE-CONTROL",
            "I-O-CONTROL",
            "SELECT",
        ]) {
            if self.consume_word("FUNCTION") {
                if self.consume_word("ALL") {
                    let _ignored = self.consume_word("INTRINSIC");
                    repo.intrinsics = IntrinsicImportPolicy::AllIntrinsic;
                    self.bare_all_intrinsics = crate::parser::BareAllIntrinsics::Enabled;
                } else {
                    let mut names = Vec::new();
                    while !self.at_env_clause_end(&[
                        "FUNCTION",
                        "PROGRAM",
                        "CLASS",
                        "INTERFACE",
                        "INTRINSIC",
                    ]) {
                        let Some((nm, sp)) = self.eat_any_word_or_string_sym() else {
                            break;
                        };
                        let alias = if self.consume_word("AS") {
                            self.eat_any_word_or_string_sym().map(|p| p.0)
                        } else {
                            None
                        };
                        names.push((nm, alias, sp));
                    }
                    if self.consume_word("INTRINSIC") {
                        if repo.intrinsics == IntrinsicImportPolicy::ExplicitOnly {
                            repo.intrinsics = IntrinsicImportPolicy::SpecificIntrinsics(Vec::new());
                        }
                        for (nm, _, sp) in names {
                            let _ignored = self.bare_functions.insert(nm);
                            repo.intrinsic_spans.push((nm, sp));
                            if let IntrinsicImportPolicy::SpecificIntrinsics(v) =
                                &mut repo.intrinsics
                            {
                                v.push(nm);
                            }
                        }
                    } else {
                        for (nm, alias, sp) in names {
                            let _ignored = self.bare_functions.insert(nm);
                            let _ignored = self.repo_user_functions.insert(nm);
                            repo.functions.push((nm, alias));
                            repo.function_spans.push(sp);
                        }
                    }
                }
            } else if self.consume_word("PROGRAM") {
                if let Some((nm, sp)) = self.eat_any_word_or_string_sym() {
                    let alias = if self.consume_word("AS") {
                        self.eat_any_word_or_string_sym().map(|p| p.0)
                    } else {
                        None
                    };
                    repo.programs.push((nm, alias, sp));
                }
            } else if self.consume_word("CLASS") {
                if let Some((nm, sp)) = self.eat_any_word_or_string_sym() {
                    let alias = if self.consume_word("AS") {
                        self.eat_any_word_or_string_sym().map(|p| p.0)
                    } else {
                        None
                    };
                    let exp = self.parse_repository_expands_clause();
                    repo.classes.push((nm, alias));
                    repo.class_spans.push(sp);
                    repo.class_expands.push(exp);
                }
            } else if self.consume_word("INTERFACE") {
                if let Some((nm, sp)) = self.eat_any_word_or_string_sym() {
                    let alias = if self.consume_word("AS") {
                        self.eat_any_word_or_string_sym().map(|p| p.0)
                    } else {
                        None
                    };
                    let exp = self.parse_repository_expands_clause();
                    repo.interfaces.push((nm, alias));
                    repo.interface_spans.push(sp);
                    repo.interface_expands.push(exp);
                }
            } else {
                self.advance();
            }
        }
        repo.terminator_span = Some(self.current_span());
        let _ignored = self.consume_period();
    }

    /// Parses optional `EXPANDS base [USING param ...]` in a `REPOSITORY` `CLASS` / `INTERFACE` entry.
    pub(super) fn parse_repository_expands_clause(
        &mut self,
    ) -> Option<crate::ast::RepositoryExpandsSpec> {
        let start = self.current_span();
        if !self.consume_word("EXPANDS") {
            return None;
        }
        let (template_name, mut end_sp) = self.eat_any_word_or_string_sym()?;
        let mut using_args = Vec::new();
        if self.consume_word("USING") {
            while !self.at_env_clause_end(&["FUNCTION", "PROGRAM", "CLASS", "INTERFACE"]) {
                let Some((arg_sym, arg_sp)) = self.eat_any_word_or_string_sym() else {
                    break;
                };
                using_args.push(arg_sym);
                end_sp = arg_sp;
            }
        }
        Some(crate::ast::RepositoryExpandsSpec {
            template_name,
            using_args,
            span: start.merge(end_sp),
        })
    }

    /// Parses `INPUT-OUTPUT SECTION.` (`FILE-CONTROL.` and `I-O-CONTROL.`).
    ///
    /// # Arguments
    ///
    /// * `io` - Mutable [`InputOutputSection`] AST node.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_input_output_section(&mut self, io: &mut InputOutputSection) -> Result<()> {
        while !self.at_eof() && !self.starts_after_env_division() {
            if self.consume_word("FILE-CONTROL") {
                let _ignored = self.consume_period();
                while self.at_word("SELECT") {
                    let entry = self.parse_select_entry()?;
                    io.file_control.push(entry);
                }
            } else if self.at_word("SELECT") {
                self.emit_missing_header(self.current_span(), "FILE-CONTROL");
                while self.at_word("SELECT") {
                    let entry = self.parse_select_entry()?;
                    io.file_control.push(entry);
                }
            } else if self.consume_word("I-O-CONTROL") {
                let _ignored = self.consume_period();
                self.parse_io_control(&mut io.io_control);
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Parses a single `SELECT [OPTIONAL] file-name ASSIGN TO ... .` entry.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_select_entry(&mut self) -> Result<FileControlEntry> {
        let start = self.current_span();
        self.advance();
        let optionality = if self.consume_word("OPTIONAL") {
            SelectOptionality::Optional
        } else {
            let _ignored = self.consume_word_pair("NOT", "OPTIONAL");
            SelectOptionality::Required
        };
        let file_name = if let Some(cur_w) = self.current_word()
            && (is_select_clause_keyword(Some(cur_w))
                || matches!(cur_w, "INPUT" | "OUTPUT" | "I-O" | "EXTEND"))
        {
            let is_mode_kw = matches!(cur_w, "INPUT" | "OUTPUT" | "I-O" | "EXTEND");
            self.emit_syntax_error(
                self.current_span(),
                &format!("syntax error, unexpected {cur_w}, expecting Identifier"),
            );
            self.advance();
            if !is_mode_kw && matches!(self.peek().kind, TokenKind::StringLit { .. }) {
                self.emit_syntax_error(self.current_span(), "syntax error, unexpected Literal");
                self.advance();
            }
            if is_mode_kw {
                self.interner.intern("__MISSING_FILE")?
            } else {
                self.interner.lookup("SELECT").unwrap_or(SymbolId::new(0))
            }
        } else if let Some((sym, _, _)) = self.eat_word() {
            sym
        } else {
            self.emit_syntax_error(start, "expected file-name after `SELECT`");
            self.interner.intern("__MISSING_FILE")?
        };

        let mut entry = FileControlEntry {
            file_name,
            optionality,
            assign_targets: Vec::new(),
            organization: FileOrganization::Sequential,
            access_mode: AccessMode::Sequential,
            record_key: None,
            alternate_keys: Vec::new(),
            relative_key: None,
            file_status: None,
            secondary_status: None,
            lock_mode: None,
            lock_batch_hint: coblang_common::FileLockBatchHint::None,
            sharing_mode: None,
            padding_char: None,
            collating_sequence: None,
            organization_clause_count: 0,
            syntax_meta: SelectSyntaxMeta::default(),
            span: start,
        };

        while !self.at_env_clause_end(&[]) {
            self.parse_select_clause(&mut entry);
        }
        let end = self.current_span();
        let _ignored = self.consume_period();
        entry.span = start.merge(end);
        Ok(entry)
    }

    /// Parses one sub-clause inside a `SELECT` file-control entry.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`FileControlEntry`].
    pub(super) fn parse_select_clause(&mut self, entry: &mut FileControlEntry) {
        let file_name = entry.file_name;
        let cl_sp = self.current_span();
        if self.consume_word("ASSIGN") {
            let _ignored = self.consume_word("TO");
            let lead_using = self.consume_any_word(&["USING", "VARYING"]);
            if self.parse_assign_targets(
                file_name,
                lead_using,
                &mut entry.assign_targets,
                &mut entry.syntax_meta.assign_meta,
            ) && entry.organization_clause_count == 0
            {
                entry.organization = FileOrganization::LineSequential;
            }
        } else if self.consume_word("ORGANIZATION") {
            let _ignored = self.consume_word("IS");
            let org_sp = self.current_span();
            entry.syntax_meta.organization_span = Some(org_sp);
            entry.organization = self.parse_file_organization();
            if matches!(
                entry.organization,
                FileOrganization::Indexed | FileOrganization::Relative
            ) {
                self.reject_in_pre_cobol74("ORGANIZATION IS INDEXED/RELATIVE", org_sp);
            }
            entry.organization_clause_count = entry.organization_clause_count.saturating_add(1);
        } else if self.consume_word_pair("RELATIVE", "KEY")
            || (self.at_word("RELATIVE")
                && matches!(self.peek_word_str_at(1), Some(w) if w == "IS" || !is_select_clause_keyword(Some(w))))
        {
            self.reject_in_pre_cobol74("RELATIVE KEY clause", cl_sp);
            let _ignored = self.consume_word("RELATIVE");
            let _ignored = self.consume_word("KEY");
            let _ignored = self.consume_word("IS");
            entry.relative_key = Some(self.parse_simple_qualified_syms());
        } else if self.consume_word_pair("RECORD", "SEQUENTIAL") {
            entry.syntax_meta.organization_span = Some(cl_sp);
            entry.organization = FileOrganization::Sequential;
            entry.organization_clause_count = entry.organization_clause_count.saturating_add(1);
        } else if matches!(
            self.current_word(),
            Some("SEQUENTIAL" | "LINE" | "RELATIVE" | "INDEXED")
        ) {
            entry.syntax_meta.organization_span = Some(cl_sp);
            entry.organization = self.parse_file_organization();
            if matches!(
                entry.organization,
                FileOrganization::Indexed | FileOrganization::Relative
            ) {
                self.reject_in_pre_cobol74("ORGANIZATION IS INDEXED/RELATIVE", cl_sp);
            }
            entry.organization_clause_count = entry.organization_clause_count.saturating_add(1);
        } else if self.consume_word("ACCESS") {
            let _ignored = self.consume_word("MODE");
            let _ignored = self.consume_word("IS");
            let mode_sp = self.current_span();
            entry.access_mode = if self.consume_word("RANDOM") {
                AccessMode::Random
            } else if self.consume_word("DYNAMIC") {
                self.reject_in_pre_cobol74("ACCESS MODE IS DYNAMIC", mode_sp);
                AccessMode::Dynamic
            } else if self.consume_word("SEQUENTIAL") {
                AccessMode::Sequential
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected Identifier, expecting DYNAMIC or RANDOM or SEQUENTIAL",
                );
                if !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                    self.advance();
                }
                AccessMode::Sequential
            };
        } else if !self.try_parse_select_key_or_status_clause(cl_sp, entry) {
            self.parse_select_tail_or_obsolete_clause(cl_sp, entry);
        }
    }
}
