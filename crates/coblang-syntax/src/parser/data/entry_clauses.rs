//! Cohesive `entry_clauses` submodule for `data`.

use super::validate_clauses::{is_data_clause_starter, is_handle_stop_clause_word};
use super::{ExternalFormPresence, is_bare_usage_keyword};
use crate::ast::{
    DataEntry, DataEntryName, ExternalLinkage, GlobalVisibility, LengthVariability, OccursClause,
    ResidencyKind, SignClause, SignPlacement, SignSeparation, TypeRole, UsageKind, ValueAtom,
    ValueClause, ValueKeywordForm, ValueRange,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};

impl Parser<'_> {
    /// Parses a `VALUE [IS]` or `VALUES [ARE]` clause inside a [`DataEntry`], validating singular/plural agreement.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_data_value_entry_clause(&mut self, entry: &mut DataEntry) -> Result<()> {
        let kw_span = self.current_span();
        let is_plural = self.consume_word("VALUES");
        if !is_plural {
            let _ignored = self.consume_word("VALUE");
        }
        entry.clause_counts.value_count = entry.clause_counts.value_count.saturating_add(1);
        let mut form = if is_plural {
            ValueKeywordForm::PluralValues
        } else {
            ValueKeywordForm::SingularValue
        };
        if !is_plural && self.at_word("ARE") {
            let bad_sp = self.current_span();
            self.advance();
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(bad_sp),
                String::from("syntax error, unexpected `ARE` after `VALUE`"),
            ));
        } else if is_plural && self.at_word("IS") {
            let bad_sp = self.current_span();
            self.advance();
            form = ValueKeywordForm::SingularValue;
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(bad_sp),
                String::from("syntax error, unexpected `IS` after `VALUES`"),
            ));
        }
        entry.clause_counts.value_form = form;
        let is_const = entry.level == LevelNumber::Constant78
            || entry.flags.residency == ResidencyKind::CompileTimeConstant;
        if is_const {
            entry.value = Some(self.parse_const_expr_value_clause(kw_span)?);
        } else {
            entry.value = Some(self.parse_value_clause_with_mode(kw_span, false)?);
        }
        Ok(())
    }

    /// Returns `true` when `CONSTANT` is recognized as a `01 ... CONSTANT` data clause keyword in the active dialect.
    #[must_use]
    pub(super) fn is_01_constant_keyword_enabled(&self) -> bool {
        if self
            .dialect
            .explicit_not_reserved_words
            .contains("CONSTANT")
        {
            return false;
        }
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
                | coblang_common::Dialect::Cobol2002
                | coblang_common::Dialect::Cobol2014
                | coblang_common::Dialect::Cobol2023
        ) || self.is_explicitly_relaxed()
            || self.dialect.reserved_words.contains("CONSTANT")
            || self.dialect.explicit_reserved_words.contains("CONSTANT")
    }

    /// Parses the body of a `01 ... CONSTANT [IS] [GLOBAL] [AS expr | FROM name]` clause after `CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    /// * `const_sp` - Source span of the `CONSTANT` keyword.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_01_constant_flag_clause(
        &mut self,
        entry: &mut DataEntry,
        const_sp: SourceSpan,
    ) -> Result<()> {
        entry.flags.residency = ResidencyKind::CompileTimeConstant;
        let mf_unconformable = self.dialect.base_dialect == coblang_common::Dialect::MicroFocus
            && !self.is_explicitly_relaxed()
            && self
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::Constant01)
                != Some(&coblang_diag::FeatureDisposition::Ok);
        if mf_unconformable {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(const_sp),
                String::from("01 CONSTANT does not conform to Micro Focus COBOL"),
            ));
            let mut open_parens = 0_i32;
            let mut bad_ident_sp = None;
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                match self.peek().kind {
                    TokenKind::LParen => open_parens += 1,
                    TokenKind::RParen => open_parens = (open_parens - 1).max(0),
                    TokenKind::Word { sym, .. }
                        if !matches!(
                            self.kw_str(sym),
                            "IS" | "GLOBAL" | "AS" | "FROM" | "LENGTH" | "BYTE-LENGTH" | "OF"
                        ) && !self.level_78_ints.contains_key(&sym)
                            && bad_ident_sp.is_none() =>
                    {
                        bad_ident_sp = Some(self.current_span());
                    }
                    _ => {}
                }
                self.advance();
            }
            if let Some(id_sp) = bad_ident_sp {
                self.emit_syntax_error(id_sp, "syntax error, unexpected Identifier");
                if open_parens > 0 {
                    while !self.at_eof() && !self.starts_after_data_division() {
                        self.advance();
                    }
                }
            }
            entry.flags.residency = ResidencyKind::AutomaticOrStatic;
            entry.picture = Some((self.interner.intern("9")?, const_sp));
            return Ok(());
        }
        let _ignored = self.consume_word("IS");
        if self.at_word("GLOBAL") {
            let g_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("GLOBAL clause", g_sp);
            entry.flags.global = GlobalVisibility::Global;
        }
        let has_from = self.consume_word("FROM");
        let has_as = !has_from && self.consume_word("AS");
        if (has_from
            || has_as
            || matches!(
                self.dialect.base_dialect,
                coblang_common::Dialect::Gnu
                    | coblang_common::Dialect::Default
                    | coblang_common::Dialect::MicroFocus
                    | coblang_common::Dialect::Cobol2023
            ))
            && !self.at_end_or_period()
        {
            let sp = self.current_span();
            if has_from && let Some((from_sym, from_sp, _)) = self.eat_word() {
                let from_kw = self.interner.lookup("FROM").unwrap_or(SymbolId::new(0));
                entry.value = Some(ValueClause {
                    values: vec![
                        ValueRange {
                            low: ValueAtom::Identifier(from_kw),
                            high: None,
                            span: const_sp,
                        },
                        ValueRange {
                            low: ValueAtom::Identifier(from_sym),
                            high: None,
                            span: from_sp,
                        },
                    ],
                    false_value: None,
                    span: sp,
                });
            } else {
                entry.value = Some(self.parse_const_expr_value_clause(sp)?);
            }
        }
        Ok(())
    }

    /// Parses storage residency/visibility/typedef clauses (`CONSTANT`, `EXTERNAL`, `GLOBAL`, `BASED`, `ANY/DYNAMIC LENGTH`, `TYPEDEF`, `TYPE`, `SAME AS`).
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    /// * `ext_form` - Mutable [`ExternalFormPresence`] state for CGI `EXTERNAL-FORM` items.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_data_storage_flag_clause(
        &mut self,
        entry: &mut DataEntry,
        ext_form: &mut ExternalFormPresence,
    ) -> Result<()> {
        if self.is_01_constant_keyword_enabled() && self.at_word("CONSTANT") {
            let const_sp = self.current_span();
            self.advance();
            self.parse_01_constant_flag_clause(entry, const_sp)?;
        } else if self.consume_cgi_or_alignment_clause(ext_form) {
        } else if self.at_word("EXTERNAL") {
            let ext_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("EXTERNAL clause", ext_sp);
            let alias = if self.consume_word("AS") {
                self.eat_any_word_or_string_sym().map(|p| p.0)
            } else {
                None
            };
            entry.flags.external = ExternalLinkage::External(alias);
        } else if self.at_word("GLOBAL") {
            let glb_sp = self.current_span();
            self.advance();
            self.reject_in_pre_cobol85("GLOBAL clause", glb_sp);
            entry.flags.global = GlobalVisibility::Global;
        } else if self.consume_word("BASED") {
            entry.flags.residency = ResidencyKind::Based;
        } else if !self
            .dialect
            .explicit_not_reserved_words
            .contains("VOLATILE")
            && self.consume_word("VOLATILE")
        {
            // ISO 2023 / IBM `VOLATILE` data description clause.
        } else if self.consume_word_pair("ANY", "LENGTH") {
            entry.flags.length_mode = LengthVariability::AnyLength;
        } else if self.consume_word_pair("ANY", "NUMERIC") {
            entry.flags.length_mode = LengthVariability::AnyNumeric;
        } else if self.consume_word("DYNAMIC") {
            let _ignored = self.consume_word("LENGTH");
            entry.flags.length_mode = LengthVariability::DynamicLength;
        } else if self.try_parse_utf8_depending_or_property_clause(entry)?
            || self.try_parse_typedef_or_like_clause(entry)
        {
        } else if let Some(sn_role) = self.try_parse_special_names_data_role() {
            entry.flags.special_names_role = Some(sn_role);
        } else if self.try_parse_data_validation_clause(entry)? {
        } else if !self.is_explicitly_relaxed()
            && matches!(self.current_word(), Some("CONSTANT" | "HANDLE"))
        {
            let bad_sp = self.current_span();
            self.emit_syntax_error(bad_sp, "syntax error, unexpected Identifier");
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                self.advance();
            }
            if entry.picture.is_none() && entry.usage.is_none() {
                entry.picture = Some((self.interner.intern("9")?, bad_sp));
            }
        } else {
            if entry.picture.is_none()
                && entry.usage.is_none()
                && entry.value.is_none()
                && entry.occurs.is_none()
                && entry.redefines.is_none()
                && entry.flags.cobol60.is_none()
                && let TokenKind::IntegerLit(sym) = self.peek().kind
                && self
                    .sym_str(sym)
                    .parse::<u8>()
                    .is_ok_and(|lv| (2..=49).contains(&lv))
            {
                entry.name = DataEntryName::Filler;
            }
            self.emit_syntax_error(
                self.current_span(),
                "unrecognized clause in data description entry",
            );
            self.advance();
        }
        Ok(())
    }

    /// Parses `BYTE-LENGTH [IS] n`, `DEPENDING [ON] name`, or `PROPERTY [WITH NO GET|SET]` data clauses.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_utf8_depending_or_property_clause(
        &mut self,
        entry: &mut DataEntry,
    ) -> Result<bool> {
        if self.at_word("BYTE-LENGTH") && !self.peek_word_at(1, "OF") {
            let bl_sp = self.current_span();
            self.advance();
            self.check_cobol2023_feature("BYTE-LENGTH data clause", bl_sp);
            let _ignored = self.consume_word("IS");
            if let Some(atom) = self.parse_value_atom()?
                && let Some(n) = self
                    .eval_const_int_atom(&atom)
                    .and_then(|v| u32::try_from(v).ok())
            {
                entry.flags.utf8_byte_length = Some((n.max(1), bl_sp));
            }
            let _ignored = self.consume_any_word(&["BYTE", "BYTES"]);
            return Ok(true);
        }
        if self.at_word("DEPENDING") {
            let dep_sp = self.current_span();
            self.advance();
            let _ignored = self.consume_word("ON");
            let path = self.parse_simple_qualified_syms();
            entry.flags.pic_depending_on = Some((path, dep_sp));
            return Ok(true);
        }
        if self.consume_word("PROPERTY") {
            let mut access = crate::ast::data_div::DataPropertyAccess::GetAndSet;
            if self.consume_word("WITH") && self.consume_word("NO") {
                if self.consume_word("GET") {
                    access = crate::ast::data_div::DataPropertyAccess::SetOnly;
                } else if self.consume_word("SET") {
                    access = crate::ast::data_div::DataPropertyAccess::GetOnly;
                }
            }
            entry.flags.property = Some(access);
            return Ok(true);
        }
        Ok(false)
    }

    /// Parses `TYPEDEF`, `TYPE [TO]`, `SAME AS`, `LIKE`, or bare `<typedef>` usage clauses.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    pub(super) fn try_parse_typedef_or_like_clause(&mut self, entry: &mut DataEntry) -> bool {
        if self.consume_word("TYPEDEF") {
            let _ignored = self.consume_word("IS");
            let strength = if self.consume_word("STRONG") {
                crate::ast::data_div::TypedefStrength::Strong
            } else {
                crate::ast::data_div::TypedefStrength::Weak
            };
            if let DataEntryName::Named(nm) = entry.name {
                let _ignored = self.declared_typedef_names.insert(nm);
            }
            entry.flags.type_role = match entry.flags.type_role {
                TypeRole::TypeInstance { type_sym, syntax } => TypeRole::Typedef {
                    base: Some((type_sym, syntax)),
                    strength,
                },
                _ => TypeRole::Typedef {
                    base: None,
                    strength,
                },
            };
            true
        } else if self.consume_word("TYPE") {
            let _ignored = self.consume_word("TO");
            if let Some((ty_sym, _, _)) = self.eat_word() {
                Self::record_typedef_ref_on_entry(
                    entry,
                    ty_sym,
                    crate::ast::data_div::TypeInstanceSyntax::TypeKeyword,
                );
            }
            true
        } else if self.consume_word_pair("SAME", "AS") {
            entry.flags.type_role = TypeRole::SameAs(self.parse_simple_qualified_syms());
            true
        } else if self.consume_word("LIKE") {
            let path = self.parse_simple_qualified_syms();
            let length_delta = self.parse_optional_like_delta();
            entry.flags.type_role = TypeRole::Like { path, length_delta };
            true
        } else if let TokenKind::Word { sym: ty_sym, .. } = self.peek().kind
            && self.declared_typedef_names.contains(&ty_sym)
        {
            self.advance();
            Self::record_typedef_ref_on_entry(
                entry,
                ty_sym,
                crate::ast::data_div::TypeInstanceSyntax::UsageKeyword,
            );
            true
        } else {
            false
        }
    }

    /// Attaches a referenced `TYPEDEF` symbol onto `entry`, preserving an existing `IS TYPEDEF` marker.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being parsed.
    /// * `ty_sym` - Referenced `TYPEDEF` [`SymbolId`].
    /// * `syntax` - Whether `TYPE [TO]` or `[USAGE]` was written.
    pub(super) fn record_typedef_ref_on_entry(
        entry: &mut DataEntry,
        ty_sym: SymbolId,
        syntax: crate::ast::data_div::TypeInstanceSyntax,
    ) {
        entry.flags.type_role = match entry.flags.type_role {
            TypeRole::Typedef { strength, .. } => TypeRole::Typedef {
                base: Some((ty_sym, syntax)),
                strength,
            },
            _ => TypeRole::TypeInstance {
                type_sym: ty_sym,
                syntax,
            },
        };
    }

    /// Parses optional `([+|-]n)` length adjustment following `LIKE data-name`.
    pub(super) fn parse_optional_like_delta(&mut self) -> i32 {
        if self.peek().kind != TokenKind::LParen {
            return 0;
        }
        self.enter_paren();
        let sign = if self.peek().kind == TokenKind::Minus {
            self.advance();
            -1_i32
        } else {
            if self.peek().kind == TokenKind::Plus {
                self.advance();
            }
            1_i32
        };
        let mut delta = 0_i32;
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            if let Ok(parsed) = self.sym_str(sym).parse::<i32>() {
                delta = parsed.saturating_mul(sign);
            }
            self.advance();
        }
        let _ignored = self.exit_paren();
        delta
    }

    /// Returns `true` when ACUCOBOL `USAGE FLOAT` / `USAGE DOUBLE` syntax is enabled in the active dialect.
    #[must_use]
    pub(super) fn is_acu_float_double_enabled(&self) -> bool {
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Acu
                | coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
                | coblang_common::Dialect::Cobol2023
        ) || self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Relaxed
            || self.dialect.reserved_words.contains("FLOAT")
            || self.dialect.reserved_words.contains("DOUBLE")
    }

    /// Parses either a standard computational/pointer `USAGE` or a `USAGE <typedef-name>` reference.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving either `Some(UsageKind)` or a `TypeRole` binding.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when synthesizing fallback `PICTURE` strings.
    pub(super) fn try_parse_usage_or_typedef(
        &mut self,
        entry: &mut DataEntry,
    ) -> Result<Option<UsageKind>> {
        let is_std_usage = is_bare_usage_keyword(self.current_word())
            || (self.is_acu_float_double_enabled()
                && matches!(self.current_word(), Some("FLOAT" | "DOUBLE")))
            || (self.is_acu_handle_word_enabled() && self.at_word("HANDLE"));
        if is_std_usage {
            let mut obj_mods = crate::ast::data_div::ObjectRefModifiers::default();
            let mut fn_proto = None;
            let u =
                self.parse_usage_kind_for_entry_with_mods(entry.name, &mut obj_mods, &mut fn_proto);
            if matches!(u, Some(UsageKind::ObjectReference(_))) {
                entry.flags.obj_ref_modifiers = obj_mods;
            }
            if u == Some(UsageKind::FunctionPointer) {
                entry.flags.fn_ptr_prototype = fn_proto;
            }
            return Ok(u);
        }
        if !self.is_acu_handle_word_enabled() && self.at_word("HANDLE") {
            let h_sp = self.current_span();
            self.emit_syntax_error(h_sp, "syntax error, unexpected Identifier");
            while !self.at_end_or_period() && !self.starts_after_data_division() {
                self.advance();
            }
            entry.picture = Some((self.interner.intern("9")?, h_sp));
            return Ok(None);
        }
        if let Some((ty_sym, _, _)) = self.eat_word() {
            Self::record_typedef_ref_on_entry(
                entry,
                ty_sym,
                crate::ast::data_div::TypeInstanceSyntax::UsageKeyword,
            );
        }
        Ok(None)
    }

    /// Returns `true` when ACUCOBOL `HANDLE` usage syntax is active in the current dialect.
    #[must_use]
    pub(crate) fn is_acu_handle_word_enabled(&self) -> bool {
        if self.dialect.explicit_not_reserved_words.contains("HANDLE") {
            return false;
        }
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Acu
                | coblang_common::Dialect::Gnu
                | coblang_common::Dialect::Default
        ) || self.dialect.reserved_words.contains("HANDLE")
    }

    /// Parses a `USAGE` representation for `entry_name`, including ACUCOBOL `HANDLE [OF type]`.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Declared [`DataEntryName`] of the data item.
    pub(crate) fn parse_usage_kind_for_entry(
        &mut self,
        entry_name: DataEntryName,
    ) -> Option<UsageKind> {
        if self.is_acu_handle_word_enabled() && self.consume_word("HANDLE") {
            let had_of = self.consume_any_word(&["OF", "IN"]);
            let subkind = if !self.at_end_or_period()
                && (had_of || !is_handle_stop_clause_word(self.current_word()))
                && let Some((sub_sym, sub_span, _)) = self.eat_word()
            {
                let sub_upper = self.sym_str(sub_sym).to_owned();
                match sub_upper.as_str() {
                    "THREAD" => crate::parser::HandleSubkind::Thread,
                    "WINDOW" | "SUBWINDOW" | "FONT" | "LAYOUT-MANAGER" => {
                        crate::parser::HandleSubkind::Window
                    }
                    "MENU" => {
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Unfinished,
                            Some(sub_span),
                            String::from("HANDLE OF MENU is not implemented"),
                        ));
                        crate::parser::HandleSubkind::Menu
                    }
                    "LABEL" | "ENTRY-FIELD" | "PUSH-BUTTON" | "CHECK-BOX" | "RADIO-BUTTON"
                    | "COMBO-BOX" | "LIST-BOX" | "SCROLL-BAR" | "FRAME" | "BAR" | "TAB-CONTROL"
                    | "BITMAP" | "TREE-VIEW" | "WEB-BROWSER" | "ACTIVE-X" | "STATUS-BAR"
                    | "GRID" => {
                        self.sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            coblang_diag::WarningGroup::Unfinished,
                            Some(sub_span),
                            String::from("HANDLE OF control-type is not implemented"),
                        ));
                        crate::parser::HandleSubkind::Control
                    }
                    _ => {
                        self.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0003Syntax,
                            Some(sub_span),
                            format!("unknown HANDLE type: {}", sub_upper.to_ascii_lowercase()),
                        ));
                        crate::parser::HandleSubkind::Generic
                    }
                }
            } else {
                crate::parser::HandleSubkind::Generic
            };
            if let DataEntryName::Named(sym) = entry_name {
                self.handle_items.insert(sym, subkind);
            }
            return Some(UsageKind::BinaryLongUnsigned);
        }
        self.parse_usage_kind()
    }

    /// Parses one of the 28 COBOL [`UsageKind`] storage representations.
    pub(crate) fn parse_usage_kind(&mut self) -> Option<UsageKind> {
        let (sym, sp, _) = self.eat_word()?;
        let kw = self.kw_str(sym).to_owned();
        let u = match kw.as_str() {
            "DISPLAY" => UsageKind::Display,
            "DISPLAY-1" => UsageKind::Display1,
            "NATIONAL" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::NationalUsage,
                    "USAGE NATIONAL",
                    sp,
                );
                UsageKind::National
            }
            "UTF-8" => {
                self.check_era_feature(coblang_diag::FeatureRuleKey::Utf8Usage, "USAGE UTF-8", sp);
                UsageKind::Utf8
            }
            "BINARY" | "COMP" | "COMPUTATIONAL" | "COMP-4" | "COMPUTATIONAL-4" => UsageKind::Binary,
            "COMP-5" | "COMPUTATIONAL-5" => UsageKind::Comp5,
            "PACKED-DECIMAL" | "COMP-3" | "COMPUTATIONAL-3" => {
                let saved = self.pos;
                let _ignored = self.consume_word("WITH");
                if self.consume_word_pair("NO", "SIGN") {
                    UsageKind::Comp6
                } else {
                    self.pos = saved;
                    UsageKind::PackedDecimal
                }
            }
            "COMP-6" | "COMPUTATIONAL-6" => UsageKind::Comp6,
            "COMP-X" | "COMPUTATIONAL-X" => UsageKind::CompX,
            "COMP-N" | "COMPUTATIONAL-N" => UsageKind::CompN,
            "COMP-1" | "COMPUTATIONAL-1" => {
                let is_bin = self
                    .word_directives
                    .comp1_directives
                    .iter()
                    .rev()
                    .find(|(off, _)| *off <= sp.start.as_u32())
                    .map_or_else(
                        || {
                            self.dialect
                                .feature_rules
                                .get(&coblang_diag::FeatureRuleKey::BinaryComp1)
                                == Some(&coblang_diag::FeatureDisposition::Ok)
                        },
                        |(_, b)| *b,
                    );
                if is_bin {
                    UsageKind::BinaryShortSigned
                } else {
                    UsageKind::FloatShort
                }
            }
            "FLOAT-SHORT" | "FLOAT" | "COMP-9" | "COMPUTATIONAL-9" => UsageKind::FloatShort,
            "COMP-2" | "COMPUTATIONAL-2" | "FLOAT-LONG" | "DOUBLE" | "COMP-10"
            | "COMPUTATIONAL-10" => UsageKind::FloatLong,
            "FLOAT-EXTENDED" | "COMP-15" | "COMPUTATIONAL-15" => UsageKind::FloatExtended,
            "FLOAT-DECIMAL-16" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::FloatDecimalUsage,
                    "FLOAT-DECIMAL-16",
                    sp,
                );
                UsageKind::FloatDecimal16
            }
            "FLOAT-DECIMAL-34" => {
                self.check_era_feature(
                    coblang_diag::FeatureRuleKey::FloatDecimalUsage,
                    "FLOAT-DECIMAL-34",
                    sp,
                );
                UsageKind::FloatDecimal34
            }
            other => return self.parse_binary_c_or_pointer_usage(other, sp),
        };
        Some(u)
    }

    /// Parses C-sized `BINARY-*` / `SIGNED-*` / `UNSIGNED-*`, `BIT`, `INDEX`, pointer, or `OBJECT REFERENCE` usages.
    ///
    /// # Arguments
    ///
    /// * `kw` - Uppercase usage keyword consumed by [`Self::parse_usage_kind`].
    /// * `sp` - Source span of `kw`.
    pub(super) fn parse_binary_c_or_pointer_usage(
        &mut self,
        kw: &str,
        sp: SourceSpan,
    ) -> Option<UsageKind> {
        let u = match kw {
            "BINARY-CHAR" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryCharUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryCharSigned
                }
            }
            "BINARY-SHORT" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryShortUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryShortSigned
                }
            }
            "BINARY-LONG" | "BINARY-INT" => {
                if self.reject_strict_binary_long(sp) {
                    return None;
                }
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryLongUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryLongSigned
                }
            }
            "SIGNED-CHAR" => UsageKind::BinaryCharSigned,
            "UNSIGNED-CHAR" => UsageKind::BinaryCharUnsigned,
            "SIGNED-SHORT" => UsageKind::BinaryShortSigned,
            "UNSIGNED-SHORT" => UsageKind::BinaryShortUnsigned,
            "SIGNED-INT" => UsageKind::BinaryLongSigned,
            "UNSIGNED-INT" => UsageKind::BinaryLongUnsigned,
            "SIGNED-LONG" => UsageKind::BinaryCLongSigned,
            "UNSIGNED-LONG" => UsageKind::BinaryCLongUnsigned,
            "BINARY-DOUBLE" | "BINARY-LONG-LONG" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryDoubleUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryDoubleSigned
                }
            }
            "BINARY-C-LONG" => {
                if self.consume_word("UNSIGNED") {
                    UsageKind::BinaryCLongUnsigned
                } else {
                    let _ignored = self.consume_word("SIGNED");
                    UsageKind::BinaryCLongSigned
                }
            }
            "BIT" => UsageKind::Bit,
            "INDEX" => UsageKind::Index,
            other => {
                let mut discarded_obj = crate::ast::data_div::ObjectRefModifiers::default();
                let mut discarded_fp = None;
                return self.parse_pointer_or_object_usage(
                    other,
                    &mut discarded_obj,
                    &mut discarded_fp,
                );
            }
        };
        Some(u)
    }

    /// Parses a standard `USAGE` keyword while capturing `OBJECT REFERENCE` modifiers or `FUNCTION-POINTER` prototypes.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Owning [`DataEntryName`].
    /// * `obj_mods` - Output [`crate::ast::data_div::ObjectRefModifiers`] receiver.
    /// * `fn_proto` - Output `FUNCTION-POINTER` prototype [`SymbolId`] receiver.
    pub(super) fn parse_usage_kind_for_entry_with_mods(
        &mut self,
        entry_name: DataEntryName,
        obj_mods: &mut crate::ast::data_div::ObjectRefModifiers,
        fn_proto: &mut Option<SymbolId>,
    ) -> Option<UsageKind> {
        if self.at_word("OBJECT") {
            self.advance();
            return self.parse_pointer_or_object_usage("OBJECT", obj_mods, fn_proto);
        }
        if self.at_word("FUNCTION-POINTER") {
            self.advance();
            return self.parse_pointer_or_object_usage("FUNCTION-POINTER", obj_mods, fn_proto);
        }
        self.parse_usage_kind_for_entry(entry_name)
    }

    /// Parses `POINTER`, `PROGRAM-POINTER`, `PROCEDURE-POINTER`, `FUNCTION-POINTER`, or `OBJECT REFERENCE` usages.
    ///
    /// # Arguments
    ///
    /// * `kw` - Canonical uppercase usage keyword string.
    /// * `obj_mods` - Output [`crate::ast::data_div::ObjectRefModifiers`] when `kw == "OBJECT"`.
    /// * `fn_proto` - Output prototype [`SymbolId`] when `kw == "FUNCTION-POINTER"`.
    pub(super) fn parse_pointer_or_object_usage(
        &mut self,
        kw: &str,
        obj_mods: &mut crate::ast::data_div::ObjectRefModifiers,
        fn_proto: &mut Option<SymbolId>,
    ) -> Option<UsageKind> {
        let u = match kw {
            "POINTER" => {
                if self.consume_word("TO") {
                    let _ignored = self.eat_word();
                } else if matches!(
                    self.peek().kind,
                    TokenKind::Word { sym, .. } if self.declared_typedef_names.contains(&sym)
                ) {
                    self.advance();
                }
                UsageKind::Pointer
            }
            "PROGRAM-POINTER" | "PROCEDURE-POINTER" => {
                if self.consume_word("TO")
                    || (!self.at_end_or_period() && !is_data_clause_starter(self.current_word()))
                {
                    let _ignored = self.consume_word("PROGRAM");
                    let _ignored = self.eat_word();
                }
                UsageKind::ProgramPointer
            }
            "FUNCTION-POINTER" => {
                let fp_sp = self.current_span();
                if self.dialect.is_strict_standard_cobol()
                    && self
                        .dialect
                        .base_dialect
                        .standard_era()
                        .is_some_and(|e| e < coblang_common::StandardEra::Cobol2014)
                {
                    self.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0009DialectUnconformable,
                        Some(fp_sp),
                        String::from("USAGE FUNCTION-POINTER does not conform to active dialect"),
                    ));
                }
                if self.consume_word("TO")
                    || self.at_word("FUNCTION")
                    || (!self.at_end_or_period() && !is_data_clause_starter(self.current_word()))
                {
                    let _ignored = self.consume_word("FUNCTION");
                    *fn_proto = self.eat_word().map(|t| t.0);
                }
                UsageKind::FunctionPointer
            }
            "ASYNC-HANDLE" => {
                let ah_sp = self.current_span();
                self.check_cobol2023_feature("USAGE ASYNC-HANDLE", ah_sp);
                UsageKind::AsyncHandle
            }
            "OBJECT" => {
                let _ignored = self.consume_word("REFERENCE");
                if self.consume_word("FACTORY") {
                    let _ignored = self.consume_word("OF");
                    obj_mods.compartment =
                        crate::ast::data_div::ObjectRefTargetCompartment::FactoryOf;
                }
                if self.at_word("ONLY") {
                    let only_sp = self.current_span();
                    self.advance();
                    obj_mods.polymorphism = crate::ast::data_div::ObjectRefPolymorphism::ExactOnly;
                    obj_mods.explicit_only_span = Some(only_sp);
                }
                let cls = if self.at_word("ACTIVE-CLASS")
                    || (!self.at_end_or_period() && !is_data_clause_starter(self.current_word()))
                {
                    self.eat_word().map(|t| t.0)
                } else {
                    None
                };
                UsageKind::ObjectReference(cls)
            }
            _ => return None,
        };
        Some(u)
    }

    /// Emits `syntax error, unexpected Identifier` and returns `true` when `BINARY-LONG` is disabled.
    ///
    /// # Arguments
    ///
    /// * `sp` - Source span of the `BINARY-LONG` / `BINARY-INT` token.
    pub(super) fn reject_strict_binary_long(&mut self, sp: SourceSpan) -> bool {
        let is_allowed_reserved = self.dialect.explicit_reserved_words.contains("BINARY-LONG")
            || self.dialect.reserved_words.contains("BINARY-LONG");
        if self.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard
            && self.dialect.relaxed_syntax == coblang_diag::RelaxedSyntaxMode::Strict
            && matches!(
                self.dialect.base_dialect,
                coblang_common::Dialect::Ibm
                    | coblang_common::Dialect::Cobol85
                    | coblang_common::Dialect::Bs2000
            )
            && !is_allowed_reserved
        {
            self.emit_syntax_error(sp, "syntax error, unexpected Identifier");
            true
        } else {
            false
        }
    }

    /// Parses `[SIGN IS] {LEADING | TRAILING} [SEPARATE [CHARACTER]]`.
    pub(super) fn parse_sign_clause(&mut self) -> SignClause {
        let placement = if self.consume_word("LEADING") {
            SignPlacement::Leading
        } else {
            let _ignored = self.consume_word("TRAILING");
            SignPlacement::Trailing
        };
        let separation = if self.consume_word("SEPARATE") {
            let _ignored = self.consume_word("CHARACTER");
            SignSeparation::SeparateCharacter
        } else {
            SignSeparation::Embedded
        };
        SignClause {
            placement,
            separation,
        }
    }

    /// Parses `OCCURS [min TO] {max | UNBOUNDED} [TIMES] [DEPENDING ON ...] [KEY ...] [INDEXED BY ...]`.
    pub(crate) fn parse_occurs_clause(&mut self) -> OccursClause {
        let span = self.current_span();
        self.parse_occurs_clause_with_mode(span, true)
    }

    /// Parses the base `OCCURS [min TO] max [TIMES] [DEPENDING ON ...]` clause for a `REPORT SECTION`
    /// entry without consuming trailing `STEP` or report `VARYING` extensions.
    pub(crate) fn parse_report_occurs_base(&mut self) -> OccursClause {
        let span = self.current_span();
        self.parse_occurs_clause_with_mode(span, false)
    }

    /// Parses `OCCURS ...` anchored at `span` (the `OCCURS` keyword span).
    ///
    /// # Arguments
    ///
    /// * `span` - Source span of the `OCCURS` keyword.
    pub(super) fn parse_occurs_clause_with_span(&mut self, span: SourceSpan) -> OccursClause {
        self.parse_occurs_clause_with_mode(span, true)
    }
}
