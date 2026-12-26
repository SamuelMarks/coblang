//! Cohesive `parser` submodule for `dialect_conf`.

use super::cli_overrides::{conf_err, parse_default_byte_value};
use super::{
    AreaCheckMode, AssignClauseDefault, BinaryByteOrder, BinarySizePolicy, BoundCheckToggle,
    ConstantFoldingMode, CopyFoldMode, DefaultColSeqMode, DialectConfig, DisplayFormatMode,
    DisplaySignMode, DpcInDataMode, ExplicitSyntaxRelaxation, FeatureDisposition, OdoComplexity,
    OdoSlidePolicy, PartialReplaceLiteralMode, PerformReturnStyle, RedefinesChainPolicy,
    RefModZeroLengthPolicy, RelaxedSyntaxMode, SQ, ScreenConflictPolicy, ScreenSectionRules,
    StickyLinkageMode, SubscriptCheckScope, TruncationMode, XmlParseMode,
};
use coblang_common::{CoblangError, CodepageId, Dialect, Result};

impl DialectConfig {
    /// Applies strongly-typed enum keys (`binary-*`, `assign-clause`, etc.) or generic feature rules.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original raw value for diagnostics.
    /// * `source_path` - Source file path.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    pub(super) fn apply_policy_or_feature_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "binary-byteorder" => match lower_val {
                "native" => self.binary_byteorder = BinaryByteOrder::Native,
                "big-endian" => self.binary_byteorder = BinaryByteOrder::BigEndian,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "binary-size" => match lower_val {
                "1-2-4-8" => self.binary_size = BinarySizePolicy::OneTwoFourEight,
                "2-4-8" => self.binary_size = BinarySizePolicy::TwoFourEight,
                "1--8" => self.binary_size = BinarySizePolicy::OneToEight,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "binary-truncate" => match lower_val {
                "yes" | "true" => self.binary_truncate = TruncationMode::TruncateToPic,
                "no" | "false" => self.binary_truncate = TruncationMode::NoTrunc,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "pretty-display" => match lower_val {
                "yes" | "true" => self.pretty_display = DisplayFormatMode::GnuPretty,
                "no" | "false" => self.pretty_display = DisplayFormatMode::GnuHardware,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "sign-ebcdic" | "display-sign" => match lower_val {
                "yes" | "true" | "ebcdic" => self.display_sign = DisplaySignMode::Ebcdic,
                "no" | "false" | "ascii" => self.display_sign = DisplaySignMode::Ascii,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "complex-odo" => match lower_val {
                "yes" | "true" => self.complex_odo = OdoComplexity::ComplexAllowed,
                "no" | "false" => self.complex_odo = OdoComplexity::SimpleIsoOnly,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "odoslide" => match lower_val {
                "yes" | "true" => {
                    self.odo_slide = OdoSlidePolicy::SlideVariablyLocated;
                    self.complex_odo = OdoComplexity::ComplexAllowed;
                }
                "no" | "false" => self.odo_slide = OdoSlidePolicy::FixedMaxOffsets,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "default-colseq" => match lower_val {
                "ebcdic" => self.default_colseq = DefaultColSeqMode::Ebcdic,
                "ascii" | "native" => self.default_colseq = DefaultColSeqMode::AsciiNative,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "default-file-colseq" => match lower_val {
                "ebcdic" => self.default_file_colseq = DefaultColSeqMode::Ebcdic,
                "ascii" | "native" => self.default_file_colseq = DefaultColSeqMode::AsciiNative,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "internal-ebcdic" => match lower_val {
                "yes" | "true" => {
                    self.internal_charset = crate::ebcdic_table::InternalCharsetMode::Ebcdic;
                    self.display_sign = DisplaySignMode::Ebcdic;
                }
                "no" | "false" => {
                    self.internal_charset = crate::ebcdic_table::InternalCharsetMode::Ascii;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "ebcdic-table" => {
                let tbl =
                    crate::ebcdic_table::EbcdicTranslationTables::from_builtin_name(lower_val)
                        .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                self.ebcdic_tables = tbl;
            }
            "indirect-redefines" => match lower_val {
                "yes" | "true" => self.indirect_redefines = RedefinesChainPolicy::IndirectAllowed,
                "no" | "false" => self.indirect_redefines = RedefinesChainPolicy::DirectOnly,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "larger-redefines" | "larger-redefines-ok" => {
                let disp = FeatureDisposition::parse_value(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                self.larger_redefines = disp;
            }
            "constant-folding" => match lower_val {
                "yes" | "true" => self.constant_folding = ConstantFoldingMode::Enabled,
                "no" | "false" => self.constant_folding = ConstantFoldingMode::Disabled,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "sticky-linkage" => match lower_val {
                "yes" | "true" => self.sticky_linkage = StickyLinkageMode::Sticky,
                "no" | "false" => self.sticky_linkage = StickyLinkageMode::Disabled,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "perform-osvs" => match lower_val {
                "yes" | "true" => self.perform_style = PerformReturnStyle::OsVsContinuation,
                "no" | "false" => self.perform_style = PerformReturnStyle::IsoStack,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                self.apply_ext_policy_or_feature_key(key, lower_val, raw_val, source_path, line)?;
            }
        }
        Ok(())
    }

    /// Applies XML/JSON, intrinsic, and generic feature-disposition `.conf` keys.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    pub(super) fn apply_ext_policy_or_feature_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "relax-syntax-checks" | "relax-syntax" => {
                self.apply_relax_syntax_key(lower_val, raw_val, source_path, line, key)?;
            }
            "defaultbyte" => {
                self.default_byte =
                    parse_default_byte_value(raw_val, lower_val, source_path, line, key)?;
            }
            "assign-clause" => match lower_val {
                "dynamic" => self.assign_clause = AssignClauseDefault::Dynamic,
                "external" | "ibm" => self.assign_clause = AssignClauseDefault::External,
                "mf" => self.assign_clause = AssignClauseDefault::MicroFocus,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "dpc-in-data" => {
                self.dpc_in_data = DpcInDataMode::parse_token(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
            }
            "xml-parse-xmlss" => match lower_val {
                "yes" | "true" => self.xml_parse_mode = XmlParseMode::Xmlss,
                "no" | "false" => self.xml_parse_mode = XmlParseMode::Compat,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "intrinsics" => {
                self.apply_intrinsics_cli_flag(raw_val);
            }
            "not-intrinsic" => {
                self.apply_not_intrinsic_cli_flag(raw_val);
            }
            "intrinsic-function" => {
                let upper = raw_val
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ)
                    .to_ascii_uppercase();
                if !upper.is_empty() {
                    let _ignored = self.disabled_intrinsics.remove(&upper);
                }
            }
            "screen-section-rules" => {
                self.screen_section_rules = ScreenSectionRules::parse_token(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
            }
            "subscript-check" => match lower_val {
                "full" => {
                    self.bounds_checks.subscript_scope = SubscriptCheckScope::FullOdo;
                }
                "max" => {
                    self.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
                }
                "yes" | "true" => {
                    self.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
                    self.bounds_checks.subscript_scope = SubscriptCheckScope::FullOdo;
                }
                "no" | "false" | "off" => {
                    self.bounds_checks.subscript = BoundCheckToggle::Disabled;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "ref-mod-zero-length" => match lower_val {
                "yes" | "true" | "ok" | "warning" => {
                    self.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
                }
                "no" | "false" | "off" | "error" | "unconformable" => {
                    self.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Forbidden;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "ref-mod-group-bounds" => match lower_val {
                "yes" | "true" | "ok" | "warning" => {
                    let _ignored = self.feature_rules.insert(
                        crate::feature_rules::FeatureRuleKey::RefModGroupBounds,
                        FeatureDisposition::Ok,
                    );
                }
                "no" | "false" | "off" | "error" | "unconformable" => {
                    let _ignored = self
                        .feature_rules
                        .remove(&crate::feature_rules::FeatureRuleKey::RefModGroupBounds);
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                self.apply_copy_or_feature_rule_key(key, lower_val, raw_val, source_path, line)?;
            }
        }
        Ok(())
    }

    /// Applies `relax-syntax-checks` / `relax-syntax` boolean `.conf` directives.
    ///
    /// # Arguments
    ///
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    /// * `key` - Configuration key name.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if `lower_val` is not a boolean token.
    pub(super) fn apply_relax_syntax_key(
        &mut self,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
        key: &str,
    ) -> Result<()> {
        match lower_val {
            "yes" | "true" => {
                self.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
                self.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
                self.screen_conflict_policy = ScreenConflictPolicy::RelaxedWarning;
                if self.area_check == AreaCheckMode::Error {
                    self.area_check = AreaCheckMode::Warn;
                }
                let _ignored = self.feature_rules.insert(
                    crate::feature_rules::FeatureRuleKey::RedefinesWithValue,
                    FeatureDisposition::Ok,
                );
            }
            "no" | "false" => {
                self.relaxed_syntax = RelaxedSyntaxMode::Strict;
                self.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
                self.screen_conflict_policy = ScreenConflictPolicy::StrictError;
                self.area_check = match self.area_check {
                    AreaCheckMode::Disabled => AreaCheckMode::Warn,
                    AreaCheckMode::Warn | AreaCheckMode::Error => AreaCheckMode::Error,
                };
                if matches!(self.base_dialect, Dialect::Gnu | Dialect::MicroFocus) {
                    let _ignored = self
                        .feature_rules
                        .entry(crate::feature_rules::FeatureRuleKey::ControlDivision)
                        .or_insert(FeatureDisposition::Ok);
                }
                let _ignored = self
                    .feature_rules
                    .remove(&crate::feature_rules::FeatureRuleKey::RedefinesWithValue);
            }
            _ => return Err(conf_err(source_path, line, key, raw_val)),
        }
        Ok(())
    }

    /// Applies preprocessor copy/replace keys and generic [`FeatureDisposition`] `.conf` rules.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    pub(super) fn apply_copy_or_feature_rule_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "fold-copy" => match lower_val {
                "lower" => self.fold_copy = CopyFoldMode::Lower,
                "upper" => self.fold_copy = CopyFoldMode::Upper,
                "none" | "no" | "false" | "off" => self.fold_copy = CopyFoldMode::Preserve,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "partial-replace-when-literal-src" => match lower_val {
                "skip" | "default" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::SkipSameLength;
                }
                "ok" | "yes" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::DefaultOk;
                }
                "error" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::Error;
                }
                "unconformable" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::Unconformable;
                }
                "warning" | "obsolete" | "archaic" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::Warning;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "reserved-words" => {
                let Some((res, ctx_words)) =
                    crate::standard_words::word_tables_for_conf_profile(lower_val)
                else {
                    return Err(conf_err(source_path, line, key, raw_val));
                };
                self.reserved_words = res;
                self.context_sensitive_words = ctx_words;
            }
            "standard-define" => {
                let parsed = lower_val
                    .parse::<u8>()
                    .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
                if parsed > 12 {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "register" => {
                self.apply_register_cli_flag(raw_val);
            }
            "file-format" => match lower_val {
                "mf" => {
                    self.file_format_profile = crate::feature_rules::FileFormatProfile::MicroFocus;
                }
                "gc" => {
                    self.file_format_profile = crate::feature_rules::FileFormatProfile::GcIsam;
                }
                "default" | "gnu" | "cobol" => {
                    self.file_format_profile =
                        crate::feature_rules::FileFormatProfile::DefaultDialect;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                return self.apply_system_or_feature_rule_key(
                    key,
                    lower_val,
                    raw_val,
                    source_path,
                    line,
                );
            }
        }
        Ok(())
    }

    /// Applies system/exception/charset keys and generic [`FeatureDisposition`] `.conf` rules.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the key is unknown or `raw_val` is invalid.
    pub(super) fn apply_system_or_feature_rule_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "system-name" => {
                for item in raw_val.split(',') {
                    let unescaped = item.replace("\\ ", " ");
                    let trimmed = unescaped.trim();
                    if !trimmed.is_empty() {
                        let _ignored = self
                            .explicit_reserved_words
                            .insert(trimmed.to_ascii_uppercase());
                    }
                }
            }
            "cobol-exceptions" => {
                if matches!(lower_val, "no" | "false" | "off") {
                    self.bounds_checks
                        .apply_ec_cli_flag(BoundCheckToggle::Disabled, "EC-ALL");
                } else {
                    self.bounds_checks
                        .apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, raw_val);
                }
            }
            "input-charset" => {
                let cp = CodepageId::from_alias(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                self.input_codepage = cp;
            }
            "exec-charset" => {
                if let Some(cp) = CodepageId::from_alias(lower_val) {
                    self.exec_codepage = cp;
                } else if Self::is_supported_exec_charset_name(lower_val) {
                    self.exec_codepage = CodepageId::Ibm037;
                } else {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "exec-national-charset" => {
                if let Some(cp) = CodepageId::from_alias(lower_val) {
                    self.exec_national_codepage = cp;
                } else if Self::is_supported_exec_charset_name(lower_val) {
                    self.exec_national_codepage = CodepageId::Ibm037;
                } else {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "recursive-check" => match lower_val {
                "yes" | "true" | "on" | "1" => {
                    self.recursive_check_policy =
                        crate::feature_rules::RecursiveCheckPolicy::Enforced;
                }
                "no" | "false" | "off" | "0" => {
                    self.recursive_check_policy =
                        crate::feature_rules::RecursiveCheckPolicy::Disabled;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                let Some(fkey) = crate::feature_rules::FeatureRuleKey::from_conf_tag(key) else {
                    return Err(CoblangError::ConfigLoad {
                        path: std::path::PathBuf::from(source_path),
                        line: coblang_common::LineNumber::from_one_based_clamped(line),
                        message: format!("unknown configuration tag `{key}`"),
                    });
                };
                let disp = FeatureDisposition::parse_value(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                if matches!(
                    fkey,
                    crate::feature_rules::FeatureRuleKey::AuthorParagraph
                        | crate::feature_rules::FeatureRuleKey::CommentParagraphs
                ) {
                    self.feature_rules
                        .insert(crate::feature_rules::FeatureRuleKey::AuthorParagraph, disp);
                    self.feature_rules.insert(
                        crate::feature_rules::FeatureRuleKey::CommentParagraphs,
                        disp,
                    );
                } else {
                    self.feature_rules.insert(fkey, disp);
                }
            }
        }
        Ok(())
    }

    /// Returns `true` when `lower_val` names a recognized built-in EBCDIC translation table.
    ///
    /// # Arguments
    ///
    /// * `lower_val` - Lowercased unquoted charset name.
    #[must_use]
    pub(super) fn is_supported_exec_charset_name(lower_val: &str) -> bool {
        crate::ebcdic_table::EbcdicTranslationTables::from_builtin_name(lower_val).is_some()
    }

    /// Applies `-fregister=name1,name2` (e.g. `LIN,COL`) onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated register specification.
    pub fn apply_register_cli_flag(&mut self, spec: &str) {
        for tok in spec.trim().trim_matches('"').trim_matches(SQ).split(',') {
            let up = tok
                .split('=')
                .next()
                .unwrap_or(tok)
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            if !up.is_empty() {
                let _ignored = self.disabled_registers.remove(&up);
                self.custom_registers.insert(up);
            }
        }
    }

    /// Applies `-fnot-register=name1,name2` onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated register specification.
    pub fn apply_not_register_cli_flag(&mut self, spec: &str) {
        for tok in spec.trim().trim_matches('"').trim_matches(SQ).split(',') {
            let up = tok
                .split('=')
                .next()
                .unwrap_or(tok)
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            if !up.is_empty() {
                let _ignored = self.custom_registers.remove(&up);
                self.disabled_registers.insert(up);
            }
        }
    }

    /// Applies `reserved:` / `-freserved=w1,w2` word specifications onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw single or comma-separated reserved word specification.
    pub fn apply_reserved_words_spec(&mut self, spec: &str) {
        for item in spec.split(',') {
            if let Some((lhs_raw, rhs_raw)) = item.split_once('=').or_else(|| item.split_once(':'))
            {
                let lhs_up = lhs_raw
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ)
                    .to_ascii_uppercase();
                let rhs_up = rhs_raw
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ)
                    .to_ascii_uppercase();
                let clean = lhs_up.trim_end_matches('*');
                if !clean.is_empty() && !rhs_up.is_empty() {
                    let _ignored = self.explicit_not_reserved_words.remove(clean);
                    if !lhs_up.ends_with('*') {
                        self.reserved_words.insert(String::from(clean));
                    }
                    self.explicit_reserved_words
                        .insert(format!("{lhs_up}={rhs_up}"));
                }
                continue;
            }
            let word = item
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            let clean = word.trim_end_matches('*');
            if !clean.is_empty() {
                let _ignored = self.explicit_not_reserved_words.remove(clean);
                if !word.ends_with('*') {
                    self.reserved_words.insert(String::from(clean));
                }
                self.explicit_reserved_words.insert(word);
            }
        }
    }

    /// Applies `not-reserved:` / `-fnot-reserved=w1,w2` word specifications onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw single or comma-separated word specification to unreserve.
    pub fn apply_not_reserved_words_spec(&mut self, spec: &str) {
        for item in spec.split(',') {
            let up = item
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            let clean = up.trim_end_matches('*');
            if !clean.is_empty() {
                let _ignored = self.reserved_words.remove(clean);
                let _ignored = self.explicit_reserved_words.remove(clean);
                self.explicit_not_reserved_words.insert(String::from(clean));
            }
        }
    }
}
