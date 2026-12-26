//! Cohesive `era_presets` submodule for `dialect_conf`.

use super::{
    AreaCheckMode, AssignClauseDefault, BinarySizePolicy, CliIntrinsicImportMode, DialectConfig,
    DisplayFormatMode, DisplaySignMode, ExplicitSyntaxRelaxation, FeatureDisposition,
    OdoComplexity, OdoSlidePolicy, PerformReturnStyle, RedefinesChainPolicy,
    RefModZeroLengthPolicy, RelaxedSyntaxMode, SQ, ScreenSectionRules, StandardEraProfile,
    StickyLinkageMode, TruncationMode,
};
use coblang_common::{Dialect, StandardEra};

impl DialectConfig {
    /// Applies `-fintrinsics=ALL` or `-fintrinsics=name1,name2` onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated intrinsic specification.
    pub fn apply_intrinsics_cli_flag(&mut self, spec: &str) {
        let trimmed = spec.trim().trim_matches('"').trim_matches(SQ);
        if trimmed.eq_ignore_ascii_case("ALL") {
            self.cli_intrinsics_mode = CliIntrinsicImportMode::All;
            return;
        }
        if self.cli_intrinsics_mode == CliIntrinsicImportMode::None {
            self.cli_intrinsics_mode = CliIntrinsicImportMode::Listed;
        }
        for tok in trimmed.split(',') {
            let up = tok.trim().to_ascii_uppercase();
            if !up.is_empty() {
                let _ignored = self.disabled_intrinsics.remove(&up);
                self.bare_intrinsics_set.insert(up);
            }
        }
    }

    /// Applies `-fnot-intrinsic=name1,name2` onto `self`, disabling matching intrinsic names.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated intrinsic names to disable.
    pub fn apply_not_intrinsic_cli_flag(&mut self, spec: &str) {
        for tok in spec.trim().trim_matches('"').trim_matches(SQ).split(',') {
            let up = tok.trim().to_ascii_uppercase();
            if !up.is_empty() {
                let _ignored = self.bare_intrinsics_set.remove(&up);
                self.disabled_intrinsics.insert(up);
            }
        }
    }

    /// Returns `true` when invoked under the GCC `gcobol` compatibility driver personality.
    #[must_use]
    pub const fn is_gcobol_flavor(&self) -> bool {
        self.driver_flags
            .contains(crate::feature_rules::DriverDialectFlag::GcobolFlavor)
    }

    /// Returns `true` when invoked under the `GnuCOBOL` `cobc` compatibility driver personality.
    #[must_use]
    pub const fn is_cobc_flavor(&self) -> bool {
        self.driver_flags
            .contains(crate::feature_rules::DriverDialectFlag::CobcFlavor)
    }

    /// Returns `true` when enforcing one of the 10 formal COBOL standards (`COBOL-60`..=`COBOL-2023`) without `gcobol` vendor relaxations.
    #[must_use]
    pub const fn is_strict_standard_cobol(&self) -> bool {
        self.base_dialect.is_standard_cobol() && !self.is_gcobol_flavor()
    }

    /// Enables the GCC `gcobol` driver compatibility mode (63-char identifiers, 38-digit `PIC`, and `gcobol` vendor extensions under `-dialect iso`).
    pub fn enable_gcobol_flavor(&mut self) {
        use crate::feature_rules::FeatureRuleKey as K;
        self.pretty_display = DisplayFormatMode::IsoStandard;
        self.driver_flags
            .set(crate::feature_rules::DriverDialectFlag::GcobolFlavor, true);
        if self.base_dialect == Dialect::Cobol2023 {
            self.max_word_length = 63;
            self.max_pic_digits = 38;
            let (res, ctx_words) = crate::standard_words::default_vendor_word_tables();
            self.reserved_words = res;
            self.context_sensitive_words = ctx_words;
            let _ignored = self.disabled_registers.remove("DEBUG-ITEM");
            for key in [
                K::EntryStatement,
                K::Constant78,
                K::AlterStatement,
                K::GotoStatementWithoutName,
                K::StopLiteral,
                K::StopLiteralStatement,
                K::MemorySizeClause,
                K::LabelRecordsClause,
                K::ValueOfClause,
                K::DataRecordsClause,
                K::MultipleFileTapeClause,
                K::SectionSegments,
                K::AuthorParagraph,
                K::CommentParagraphs,
                K::DebuggingLine,
                K::DebuggingMode,
                K::UseForDebugging,
            ] {
                let _ignored = self.feature_rules.insert(key, FeatureDisposition::Ok);
            }
        }
    }

    /// Returns `true` when `word_upper` (already uppercase) is an active hard reserved word in `self`.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase token text.
    #[must_use]
    pub fn is_reserved_word(&self, word_upper: &str) -> bool {
        if self.explicit_not_reserved_words.contains(word_upper) {
            return false;
        }
        self.reserved_words.contains(word_upper)
            || self.explicit_reserved_words.contains(word_upper)
    }

    /// Returns `true` when `word_upper` (already uppercase) is an active context-sensitive word in `self`.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase token text.
    #[must_use]
    pub fn is_context_sensitive_word(&self, word_upper: &str) -> bool {
        if self.explicit_not_reserved_words.contains(word_upper) {
            return false;
        }
        self.context_sensitive_words.contains(word_upper)
    }

    /// Returns `true` when canonical uppercase `intrinsic_name` is active in this dialect configuration.
    ///
    /// # Arguments
    ///
    /// * `intrinsic_name` - Canonical uppercase intrinsic name (e.g. `"ABS"` or `"SUBSTITUTE"`).
    #[must_use]
    pub fn is_intrinsic_enabled(&self, intrinsic_name: &str) -> bool {
        let upper = intrinsic_name.trim().to_ascii_uppercase();
        if self.disabled_intrinsics.contains(upper.as_str()) {
            return false;
        }
        if self.cli_intrinsics_mode == CliIntrinsicImportMode::All
            || self.bare_intrinsics_set.contains(upper.as_str())
        {
            return true;
        }
        if self.is_gcobol_flavor() {
            return true;
        }
        if let Some(era) = self.base_dialect.standard_era() {
            if era <= StandardEra::Cobol74 {
                return false;
            }
            return crate::standard_words::intrinsic_standard_era(&upper)
                .is_some_and(|intro| era >= intro);
        }
        if self.base_dialect == Dialect::Acu {
            return is_acu_dialect_intrinsic(&upper);
        }
        true
    }

    /// Returns `true` when `intrinsic_name` was imported for bare (no-`FUNCTION`) calls via CLI/config.
    ///
    /// # Arguments
    ///
    /// * `intrinsic_name` - Canonical uppercase intrinsic name.
    #[must_use]
    pub fn is_bare_intrinsic_imported(&self, intrinsic_name: &str) -> bool {
        if !self.is_intrinsic_enabled(intrinsic_name) {
            return false;
        }
        match self.cli_intrinsics_mode {
            CliIntrinsicImportMode::None => false,
            CliIntrinsicImportMode::All => true,
            CliIntrinsicImportMode::Listed => self.bare_intrinsics_set.contains(intrinsic_name),
        }
    }
}

/// Returns `true` when `name` belongs to the ACUCOBOL-GT (`-std=acu`) intrinsic set.
///
/// # Arguments
///
/// * `name` - Canonical uppercase intrinsic name.
#[must_use]
pub(super) fn is_acu_dialect_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "ABS"
            | "ACOS"
            | "ANNUITY"
            | "ASIN"
            | "ATAN"
            | "CHAR"
            | "COS"
            | "CURRENT-DATE"
            | "DATE-OF-INTEGER"
            | "DAY-OF-INTEGER"
            | "FACTORIAL"
            | "INTEGER"
            | "INTEGER-OF-DATE"
            | "INTEGER-OF-DAY"
            | "INTEGER-PART"
            | "LENGTH"
            | "LOG"
            | "LOG10"
            | "LOWER-CASE"
            | "MAX"
            | "MEAN"
            | "MEDIAN"
            | "MIDRANGE"
            | "MIN"
            | "MOD"
            | "NUMVAL"
            | "NUMVAL-C"
            | "ORD"
            | "ORD-MAX"
            | "ORD-MIN"
            | "PRESENT-VALUE"
            | "RANDOM"
            | "RANGE"
            | "REM"
            | "REVERSE"
            | "SIN"
            | "SQRT"
            | "STANDARD-DEVIATION"
            | "SUM"
            | "TAN"
            | "UPPER-CASE"
            | "VARIANCE"
            | "WHEN-COMPILED"
    )
}

/// Populates default preprocessor feature dispositions (`word-continuation`, `define-constant-directive`).
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
/// * `dialect` - Requested [`Dialect`].
pub(super) fn apply_preprocessor_feature_defaults(cfg: &mut DialectConfig, dialect: Dialect) {
    let (word_cont, def_const) = match dialect {
        Dialect::Cobol2014 | Dialect::Cobol2023 => (
            FeatureDisposition::Archaic,
            FeatureDisposition::Unconformable,
        ),
        Dialect::Gnu | Dialect::Default => {
            (FeatureDisposition::Warning, FeatureDisposition::Archaic)
        }
        Dialect::MicroFocus => (FeatureDisposition::Ok, FeatureDisposition::Ok),
        Dialect::Cobol60
        | Dialect::Cobol61
        | Dialect::Cobol61Extended
        | Dialect::Cobol65
        | Dialect::Cobol68
        | Dialect::Cobol74
        | Dialect::Cobol85
        | Dialect::Cobol2002
        | Dialect::Ibm
        | Dialect::Bs2000
        | Dialect::Acu
        | Dialect::XOpen => (FeatureDisposition::Ok, FeatureDisposition::Unconformable),
    };
    cfg.feature_rules.insert(
        crate::feature_rules::FeatureRuleKey::WordContinuation,
        word_cont,
    );
    cfg.feature_rules.insert(
        crate::feature_rules::FeatureRuleKey::DefineConstantDirective,
        def_const,
    );
}

impl StandardEraProfile {
    /// Computes the exhaustive [`StandardEraProfile`] for `era` using chronological ordering on [`StandardEra`].
    ///
    /// # Arguments
    ///
    /// * `era` - Target formal standard era (`Cobol60`..=`Cobol2023`).
    #[must_use]
    pub fn for_era(era: StandardEra) -> Self {
        let gate = |ok: bool| {
            if ok {
                FeatureDisposition::Ok
            } else {
                FeatureDisposition::Unconformable
            }
        };
        let is_modern_2002 = era >= StandardEra::Cobol2002;
        Self {
            era,
            area_check: if is_modern_2002 {
                AreaCheckMode::Disabled
            } else {
                AreaCheckMode::Error
            },
            max_word_length: if is_modern_2002 { 31 } else { 30 },
            max_literal_length: if is_modern_2002 {
                8191
            } else if era == StandardEra::Cobol85 {
                160
            } else {
                120
            },
            max_pic_digits: if is_modern_2002 { 31 } else { 18 },
            larger_redefines: if is_modern_2002 {
                FeatureDisposition::Error
            } else {
                FeatureDisposition::Unconformable
            },
            screen_section_rules: if is_modern_2002 {
                ScreenSectionRules::Std
            } else {
                ScreenSectionRules::Gc
            },
            constant_section: gate(era <= StandardEra::Cobol65),
            note_statement: gate(era <= StandardEra::Cobol68),
            examine_statement: if era <= StandardEra::Cobol68 {
                FeatureDisposition::Ok
            } else if era == StandardEra::Cobol74 {
                FeatureDisposition::Obsolete
            } else {
                FeatureDisposition::Unconformable
            },
            renames_clause: gate(era >= StandardEra::Cobol61),
            sort_statement: gate(era >= StandardEra::Cobol61Extended),
            report_writer: gate(era >= StandardEra::Cobol61Extended),
            indexed_by_clause: gate(era >= StandardEra::Cobol65),
            search_statement: gate(era >= StandardEra::Cobol65),
            copy_statement: gate(era >= StandardEra::Cobol65),
            call_statement: gate(era >= StandardEra::Cobol68),
            communication_section: match era {
                StandardEra::Cobol68 | StandardEra::Cobol74 => FeatureDisposition::Ok,
                StandardEra::Cobol85 => FeatureDisposition::Obsolete,
                StandardEra::Cobol60
                | StandardEra::Cobol61
                | StandardEra::Cobol61Extended
                | StandardEra::Cobol65
                | StandardEra::Cobol2002
                | StandardEra::Cobol2014
                | StandardEra::Cobol2023 => FeatureDisposition::Unconformable,
            },
            inspect_statement: gate(era >= StandardEra::Cobol74),
            string_statement: gate(era >= StandardEra::Cobol74),
            unstring_statement: gate(era >= StandardEra::Cobol74),
            merge_statement: gate(era >= StandardEra::Cobol74),
            indexed_organization: gate(era >= StandardEra::Cobol74),
            scope_terminators: gate(era >= StandardEra::Cobol85),
            evaluate_statement: gate(era >= StandardEra::Cobol85),
            initialize_statement: gate(era >= StandardEra::Cobol85),
            reference_modification: gate(era >= StandardEra::Cobol85),
            replace_statement: gate(era >= StandardEra::Cobol85),
            free_format: gate(is_modern_2002),
            oo_cobol: gate(is_modern_2002),
            national_usage: gate(is_modern_2002),
            allocate_statement: gate(is_modern_2002),
            ec_exception: gate(is_modern_2002),
            function_id: gate(is_modern_2002),
            usage_type: FeatureDisposition::Unconformable,
            type_to_clause: gate(is_modern_2002),
            float_decimal_usage: gate(era >= StandardEra::Cobol2014),
            validate_statement: gate(is_modern_2002),
            utf8_usage: gate(era >= StandardEra::Cobol2023),
            utf8_literals: gate(era >= StandardEra::Cobol2023),
            json_statement: gate(era >= StandardEra::Cobol2023),
            continue_after: gate(era >= StandardEra::Cobol2023),
            transaction_statement: gate(era >= StandardEra::Cobol2023),
        }
    }

    /// Applies this [`StandardEraProfile`] onto `cfg`, populating limits, format rules, and `feature_rules`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`DialectConfig`] updated in place.
    pub fn apply_to_config(&self, cfg: &mut DialectConfig) {
        use crate::feature_rules::FeatureRuleKey as K;
        let (era_reserved, era_context) =
            crate::standard_words::standard_word_tables_for_era(self.era);
        cfg.reserved_words = era_reserved;
        cfg.context_sensitive_words = era_context;
        cfg.area_check = self.area_check;
        cfg.max_word_length = self.max_word_length;
        cfg.max_literal_length = self.max_literal_length;
        cfg.max_pic_digits = self.max_pic_digits;
        cfg.pretty_display = DisplayFormatMode::IsoStandard;
        cfg.larger_redefines = self.larger_redefines;
        cfg.screen_section_rules = self.screen_section_rules;
        let _ignored = cfg
            .feature_rules
            .insert(K::ConstantSection, self.constant_section);
        let _ignored = cfg
            .feature_rules
            .insert(K::EntryStatement, FeatureDisposition::Unconformable);
        let _ignored = cfg
            .feature_rules
            .insert(K::Constant78, FeatureDisposition::Unconformable);
        if self.era >= StandardEra::Cobol2002 {
            let _ignored = cfg.disabled_registers.insert(String::from("WHEN-COMPILED"));
            let _ignored = cfg.disabled_registers.insert(String::from("DEBUG-ITEM"));
            Self::apply_uniform_obsolete_or_deleted_rules(cfg, FeatureDisposition::Unconformable);
            if self.era == StandardEra::Cobol2002 {
                let _ignored = cfg.explicit_reserved_words.insert(String::from("TERMINAL"));
                let _ignored = cfg.explicit_reserved_words.insert(String::from("SEND"));
            }
            if self.era < StandardEra::Cobol2023 {
                let _ignored = cfg
                    .feature_rules
                    .insert(K::Utf8Literals, self.utf8_literals);
                let _ignored = cfg
                    .feature_rules
                    .insert(K::HexadecimalUtf8Literals, self.utf8_literals);
            }
        }
        if self.era <= StandardEra::Cobol74 {
            self.apply_pre_cobol85_era_rules(cfg);
        } else if self.era == StandardEra::Cobol85 {
            let _ignored = cfg
                .feature_rules
                .insert(K::NoteStatement, self.note_statement);
            let _ignored = cfg
                .feature_rules
                .insert(K::ExamineStatement, self.examine_statement);
            Self::apply_uniform_obsolete_or_deleted_rules(cfg, FeatureDisposition::Obsolete);
        }
        for (key, disp) in [
            (K::RenamesClause, self.renames_clause),
            (K::IndexedByClause, self.indexed_by_clause),
            (K::CopyStatement, self.copy_statement),
            (K::CallStatement, self.call_statement),
            (K::CommunicationSection, self.communication_section),
            (K::IndexedOrganization, self.indexed_organization),
            (K::ScopeTerminators, self.scope_terminators),
            (K::ReferenceModification, self.reference_modification),
            (K::ReplaceStatement, self.replace_statement),
            (K::FreeFormat, self.free_format),
            (K::OoCobol, self.oo_cobol),
            (K::NationalUsage, self.national_usage),
            (K::AllocateStatement, self.allocate_statement),
            (K::EcException, self.ec_exception),
            (K::FunctionId, self.function_id),
            (K::UsageType, self.usage_type),
            (K::TypeToClause, self.type_to_clause),
            (K::FloatDecimalUsage, self.float_decimal_usage),
            (K::ValidateStatement, self.validate_statement),
            (K::Utf8Usage, self.utf8_usage),
            (K::JsonStatement, self.json_statement),
            (K::ContinueAfter, self.continue_after),
            (K::TransactionStatement, self.transaction_statement),
        ] {
            let _ignored = cfg.feature_rules.insert(key, disp);
        }
    }

    /// Sets uniform `Obsolete` (`COBOL-85`) or `Unconformable` (`COBOL-2002`+) dispositions across the 13 ANSI-85 obsolete elements.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`DialectConfig`] updated in place.
    /// * `disp` - Target [`FeatureDisposition`] (`Obsolete` or `Unconformable`).
    pub(super) fn apply_uniform_obsolete_or_deleted_rules(
        cfg: &mut DialectConfig,
        disp: FeatureDisposition,
    ) {
        use crate::feature_rules::FeatureRuleKey as K;
        for key in [
            K::AlterStatement,
            K::GotoStatementWithoutName,
            K::StopLiteral,
            K::StopLiteralStatement,
            K::MemorySizeClause,
            K::LabelRecordsClause,
            K::ValueOfClause,
            K::DataRecordsClause,
            K::MultipleFileTapeClause,
            K::SectionSegments,
            K::AuthorParagraph,
            K::CommentParagraphs,
            K::DebuggingLine,
            K::DebuggingMode,
            K::UseForDebugging,
        ] {
            let _ignored = cfg.feature_rules.insert(key, disp);
        }
    }

    /// Populates pre-`COBOL-85` (`COBOL-60`..=`COBOL-74`) feature dispositions on `cfg`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`DialectConfig`] updated in place.
    pub(super) fn apply_pre_cobol85_era_rules(&self, cfg: &mut DialectConfig) {
        use crate::feature_rules::FeatureRuleKey as K;
        let debug_disp = if self.era == StandardEra::Cobol74 {
            FeatureDisposition::Ok
        } else {
            FeatureDisposition::Unconformable
        };
        for (key, disp) in [
            (K::AlterStatement, FeatureDisposition::Ok),
            (K::GotoStatementWithoutName, FeatureDisposition::Ok),
            (K::StopLiteral, FeatureDisposition::Ok),
            (K::StopLiteralStatement, FeatureDisposition::Ok),
            (K::MemorySizeClause, FeatureDisposition::Ok),
            (K::LabelRecordsClause, FeatureDisposition::Ok),
            (K::ValueOfClause, FeatureDisposition::Ok),
            (K::DataRecordsClause, FeatureDisposition::Ok),
            (K::MultipleFileTapeClause, FeatureDisposition::Ok),
            (K::SectionSegments, FeatureDisposition::Ok),
            (K::AuthorParagraph, FeatureDisposition::Ok),
            (K::CommentParagraphs, FeatureDisposition::Ok),
            (K::DebuggingLine, debug_disp),
            (K::DebuggingMode, debug_disp),
            (K::UseForDebugging, debug_disp),
            (K::NoteStatement, self.note_statement),
            (K::ExamineStatement, self.examine_statement),
            (K::SortStatement, self.sort_statement),
            (K::ReportWriter, self.report_writer),
            (K::SearchStatement, self.search_statement),
            (K::InspectStatement, self.inspect_statement),
            (K::StringStatement, self.string_statement),
            (K::UnstringStatement, self.unstring_statement),
            (K::MergeStatement, self.merge_statement),
            (K::EvaluateStatement, self.evaluate_statement),
            (K::InitializeStatement, self.initialize_statement),
            (K::OoCobol, self.oo_cobol),
            (K::UsageType, self.usage_type),
        ] {
            let _ignored = cfg.feature_rules.insert(key, disp);
        }
    }
}

/// Applies IBM Enterprise COBOL preset overrides to `cfg`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
pub(super) const fn apply_ibm_dialect_overrides(cfg: &mut DialectConfig) {
    cfg.max_word_length = 30;
    cfg.area_check = AreaCheckMode::Warn;
    cfg.binary_size = BinarySizePolicy::TwoFourEight;
    cfg.display_sign = DisplaySignMode::Ebcdic;
    cfg.complex_odo = OdoComplexity::ComplexAllowed;
    cfg.odo_slide = OdoSlidePolicy::SlideVariablyLocated;
    cfg.indirect_redefines = RedefinesChainPolicy::IndirectAllowed;
    cfg.larger_redefines = FeatureDisposition::Warning;
    cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    cfg.sticky_linkage = StickyLinkageMode::Sticky;
    cfg.perform_style = PerformReturnStyle::OsVsContinuation;
    cfg.assign_clause = AssignClauseDefault::External;
    cfg.pretty_display = DisplayFormatMode::GnuHardware;
}

/// Applies Micro Focus COBOL preset overrides to `cfg`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
pub(super) fn apply_mf_dialect_overrides(cfg: &mut DialectConfig) {
    cfg.binary_size = BinarySizePolicy::OneToEight;
    cfg.binary_truncate = TruncationMode::NoTrunc;
    cfg.complex_odo = OdoComplexity::ComplexAllowed;
    cfg.indirect_redefines = RedefinesChainPolicy::IndirectAllowed;
    cfg.larger_redefines = FeatureDisposition::Ok;
    cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    cfg.assign_clause = AssignClauseDefault::MicroFocus;
    cfg.screen_section_rules = ScreenSectionRules::Mf;
    let _ignored = cfg.feature_rules.insert(
        crate::feature_rules::FeatureRuleKey::MoveNonintegerToAlphanumeric,
        FeatureDisposition::Warning,
    );
}

/// Applies preset differences for each [`Dialect`] variant.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] initialized with ISO/default values.
/// * `dialect` - Requested [`Dialect`].
pub(super) fn apply_dialect_overrides(cfg: &mut DialectConfig, dialect: Dialect) {
    apply_preprocessor_feature_defaults(cfg, dialect);
    if let Some(era) = dialect.standard_era() {
        StandardEraProfile::for_era(era).apply_to_config(cfg);
        return;
    }
    match dialect {
        Dialect::Gnu | Dialect::Default => {
            cfg.complex_odo = if dialect == Dialect::Gnu {
                OdoComplexity::SimpleIsoOnly
            } else {
                OdoComplexity::ComplexAllowed
            };
            cfg.indirect_redefines = RedefinesChainPolicy::DirectOnly;
            cfg.larger_redefines = FeatureDisposition::Error;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
        }
        Dialect::Ibm => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            apply_ibm_dialect_overrides(cfg);
        }
        Dialect::MicroFocus => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            apply_mf_dialect_overrides(cfg);
        }
        Dialect::Bs2000 => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        }
        Dialect::Acu => {
            let (res, ctx_words) = crate::standard_words::acu_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
            cfg.screen_section_rules = ScreenSectionRules::Acu;
            cfg.default_byte = Some(b' ');
        }
        Dialect::XOpen
        | Dialect::Cobol60
        | Dialect::Cobol61
        | Dialect::Cobol61Extended
        | Dialect::Cobol65
        | Dialect::Cobol68
        | Dialect::Cobol74
        | Dialect::Cobol85
        | Dialect::Cobol2002
        | Dialect::Cobol2014
        | Dialect::Cobol2023 => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
            cfg.screen_section_rules = ScreenSectionRules::Xopen;
        }
    }
}
