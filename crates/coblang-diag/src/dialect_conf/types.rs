//! Cohesive `types` submodule for `dialect_conf`.

use super::cli_overrides::{conf_err, strip_conf_comment};
use super::era_presets::apply_dialect_overrides;
use super::{
    AreaCheckMode, AssignClauseDefault, BinaryByteOrder, BinarySizePolicy, BoundCheckToggle,
    CliIntrinsicImportMode, ConstantFoldingMode, CopyFoldMode, DefaultColSeqMode, DialectConfig,
    DisplayFormatMode, DisplaySignMode, DpcInDataMode, ExplicitSyntaxRelaxation,
    FeatureDisposition, INCLUDE_TAB, INCLUDEIF_TAB, InitialBoundsChecks, OdoComplexity,
    OdoSlidePolicy, PartialReplaceLiteralMode, PerformReturnStyle, RedefinesChainPolicy,
    RefModZeroLengthPolicy, RelaxedSyntaxMode, SQ, ScreenConflictPolicy, ScreenSectionRules,
    SourceFormatVariant, StickyLinkageMode, SubscriptCheckScope, TruncationMode, XmlParseMode,
};
use coblang_common::{
    CoblangError, CodepageId, Dialect, Result, SourceFormat, TargetArch, TargetDataModel,
    TargetOsFamily,
};
use std::collections::{BTreeMap, BTreeSet};

/// Returns the host compile-time default [`TargetDataModel`] (`Llp64` on Windows, `Lp64` on Unix).
#[must_use]
pub(super) const fn default_host_data_model() -> TargetDataModel {
    #[cfg(windows)]
    {
        TargetDataModel::Llp64
    }
    #[cfg(not(windows))]
    {
        TargetDataModel::Lp64
    }
}

/// Returns the host compile-time default [`TargetArch`].
#[must_use]
pub(super) const fn default_host_target_arch() -> TargetArch {
    #[cfg(target_arch = "aarch64")]
    {
        TargetArch::Aarch64
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TargetArch::X86_64
    }
}

/// Returns the host compile-time default [`TargetOsFamily`].
#[must_use]
pub(super) const fn default_host_target_os() -> TargetOsFamily {
    #[cfg(windows)]
    {
        TargetOsFamily::Windows
    }
    #[cfg(target_os = "macos")]
    {
        TargetOsFamily::MacOs
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        TargetOsFamily::Linux
    }
}

impl Default for InitialBoundsChecks {
    /// Returns all bounds checks disabled by default.
    fn default() -> Self {
        Self {
            subscript: BoundCheckToggle::Disabled,
            subscript_scope: SubscriptCheckScope::FullOdo,
            odo: BoundCheckToggle::Disabled,
            refmod: BoundCheckToggle::Disabled,
            ref_mod_zero_length: RefModZeroLengthPolicy::Forbidden,
        }
    }
}

impl InitialBoundsChecks {
    /// Applies a CLI `-fec=<spec>` or `-fno-ec=<spec>` exception selector.
    ///
    /// # Arguments
    ///
    /// * `toggle` - Target [`BoundCheckToggle`] state (`EnabledFatal` or `Disabled`).
    /// * `raw_spec` - Exception name selector (e.g. `"ALL"`, `"BOUND"`, `"EC-BOUND-SUBSCRIPT"`).
    pub fn apply_ec_cli_flag(&mut self, toggle: BoundCheckToggle, raw_spec: &str) {
        let lower = raw_spec.trim().to_ascii_lowercase();
        let norm = lower.strip_prefix("ec-").unwrap_or(&lower);
        match norm {
            "all" | "bound" => {
                self.subscript = toggle;
                self.odo = toggle;
                self.refmod = toggle;
            }
            "bound-subscript" => self.subscript = toggle,
            "bound-odo" => self.odo = toggle,
            "bound-ref-mod" => self.refmod = toggle,
            _ => {}
        }
    }
}

impl FeatureDisposition {
    /// Parses a `.conf` disposition value keyword.
    ///
    /// # Arguments
    ///
    /// * `val` - Trimmed lowercase configuration value string.
    #[must_use]
    pub fn parse_value(val: &str) -> Option<Self> {
        match val {
            "ok" | "yes" | "true" => Some(Self::Ok),
            "warning" => Some(Self::Warning),
            "archaic" => Some(Self::Archaic),
            "obsolete" => Some(Self::Obsolete),
            "skip" | "ignore" => Some(Self::Ignore),
            "error" | "no" | "false" => Some(Self::Error),
            "unconformable" => Some(Self::Unconformable),
            _ => None,
        }
    }
}

impl DpcInDataMode {
    /// Parses a case-insensitive `dpc-in-data` token (`"none"`, `"xml"`, `"json"`, `"all"`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed option value.
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        let lower = raw
            .trim()
            .trim_matches('"')
            .trim_matches(SQ)
            .to_ascii_lowercase();
        match lower.as_str() {
            "none" | "no" | "false" => Some(Self::None),
            "xml" => Some(Self::Xml),
            "json" => Some(Self::Json),
            "all" | "yes" | "true" => Some(Self::All),
            _ => None,
        }
    }

    /// Returns `true` if `XML GENERATE` should format decimal points with `,` under `DECIMAL-POINT IS COMMA`.
    #[must_use]
    pub const fn applies_to_xml(self) -> bool {
        matches!(self, Self::Xml | Self::All)
    }

    /// Returns `true` if `JSON GENERATE` should format decimal points with `,` under `DECIMAL-POINT IS COMMA`.
    #[must_use]
    pub const fn applies_to_json(self) -> bool {
        matches!(self, Self::Json | Self::All)
    }
}

impl ScreenSectionRules {
    /// Parses a case-insensitive `-fscreen-section-rules=` token.
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed option value.
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        let lower = raw
            .trim()
            .trim_matches('"')
            .trim_matches(SQ)
            .to_ascii_lowercase();
        match lower.as_str() {
            "gc" | "gnu" | "gnucobol" => Some(Self::Gc),
            "std" | "standard" | "iso" => Some(Self::Std),
            "acu" | "acucobol" => Some(Self::Acu),
            "mf" | "microfocus" => Some(Self::Mf),
            "rm" | "rmcobol" => Some(Self::Rm),
            "xopen" => Some(Self::Xopen),
            _ => None,
        }
    }
}

impl DialectConfig {
    /// Maps a built-in standard `.conf` filename (e.g. `"cobol2014.conf"`) to its [`Dialect`].
    ///
    /// # Arguments
    ///
    /// * `filename` - Basename or relative path passed to `-conf=` or `include`.
    #[must_use]
    pub fn builtin_from_conf_filename(filename: &str) -> Option<Dialect> {
        let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
        match base {
            "default.conf" | "lax.conf-inc" => Some(Dialect::Default),
            "cobol60.conf" | "cobol-60.conf" => Some(Dialect::Cobol60),
            "cobol61.conf" | "cobol-61.conf" => Some(Dialect::Cobol61),
            "cobol61ext.conf" | "cobol61-extended.conf" | "cobol-61-extended.conf" => {
                Some(Dialect::Cobol61Extended)
            }
            "cobol65.conf" | "cobol-65.conf" => Some(Dialect::Cobol65),
            "cobol68.conf" | "cobol-68.conf" => Some(Dialect::Cobol68),
            "cobol74.conf" | "cobol-74.conf" => Some(Dialect::Cobol74),
            "cobol85.conf" | "cobol-85.conf" => Some(Dialect::Cobol85),
            "cobol2002.conf" | "cobol-2002.conf" => Some(Dialect::Cobol2002),
            "cobol2014.conf" | "cobol-2014.conf" | "strict.conf" => Some(Dialect::Cobol2014),
            "cobol2023.conf" | "cobol-2023.conf" => Some(Dialect::Cobol2023),
            "gnu.conf" => Some(Dialect::Gnu),
            "ibm.conf" | "ibm-strict.conf" | "mvs.conf" | "mvs-strict.conf" => Some(Dialect::Ibm),
            "mf.conf" | "mf-strict.conf" | "rm.conf" | "rm-strict.conf" | "realia.conf"
            | "realia-strict.conf" | "gcos.conf" | "gcos-strict.conf" => Some(Dialect::MicroFocus),
            "bs2000.conf" | "bs2000-strict.conf" => Some(Dialect::Bs2000),
            "acu.conf" | "acu-strict.conf" => Some(Dialect::Acu),
            "xopen.conf" => Some(Dialect::XOpen),
            _ => None,
        }
    }

    /// Constructs the built-in [`DialectConfig`] preset for `dialect`.
    ///
    /// # Arguments
    ///
    /// * `dialect` - Target COBOL [`Dialect`] preset.
    #[must_use]
    pub fn for_dialect(dialect: Dialect) -> Self {
        let (default_reserved, default_context) =
            crate::standard_words::default_vendor_word_tables();
        let mut cfg = Self {
            base_dialect: dialect,
            profile_name: String::from(dialect.as_str()),
            tab_width: 8,
            tab_stops: Vec::new(),
            source_format_override: None,
            format_variant: SourceFormatVariant::Default,
            fold_copy: CopyFoldMode::Preserve,
            partial_replace_literal_src: PartialReplaceLiteralMode::SkipSameLength,
            pre_copybooks: Vec::new(),
            area_check: AreaCheckMode::Disabled,
            text_column: 72,
            max_word_length: 63,
            max_literal_length: 8191,
            max_pic_digits: 38,
            binary_byteorder: BinaryByteOrder::BigEndian,
            target_arch: default_host_target_arch(),
            target_os: default_host_target_os(),
            data_model: default_host_data_model(),
            pointer_width: default_host_data_model().pointer_byte_width(),
            binary_size: BinarySizePolicy::OneTwoFourEight,
            binary_truncate: TruncationMode::TruncateToPic,
            pretty_display: DisplayFormatMode::GnuPretty,
            display_sign: DisplaySignMode::Ascii,
            complex_odo: OdoComplexity::SimpleIsoOnly,
            odo_slide: OdoSlidePolicy::FixedMaxOffsets,
            default_colseq: DefaultColSeqMode::AsciiNative,
            default_file_colseq: DefaultColSeqMode::AsciiNative,
            internal_charset: crate::ebcdic_table::InternalCharsetMode::Ascii,
            ebcdic_tables: crate::ebcdic_table::EbcdicTranslationTables::default(),
            input_codepage: CodepageId::Utf8,
            exec_codepage: CodepageId::Utf8,
            exec_national_codepage: CodepageId::Utf16Be,
            bounds_checks: InitialBoundsChecks::default(),
            indirect_redefines: RedefinesChainPolicy::DirectOnly,
            larger_redefines: FeatureDisposition::Error,
            relaxed_syntax: RelaxedSyntaxMode::Strict,
            explicit_relax_syntax: ExplicitSyntaxRelaxation::DefaultStandard,
            constant_folding: ConstantFoldingMode::Enabled,
            sticky_linkage: StickyLinkageMode::Disabled,
            perform_style: PerformReturnStyle::IsoStack,
            assign_clause: AssignClauseDefault::Dynamic,
            default_byte: None,
            dpc_in_data: DpcInDataMode::None,
            xml_parse_mode: XmlParseMode::Xmlss,
            cli_intrinsics_mode: CliIntrinsicImportMode::None,
            bare_intrinsics_set: BTreeSet::new(),
            disabled_intrinsics: BTreeSet::new(),
            screen_section_rules: ScreenSectionRules::Gc,
            screen_conflict_policy: ScreenConflictPolicy::StrictError,
            custom_registers: BTreeSet::new(),
            disabled_registers: BTreeSet::new(),
            explicit_reserved_words: BTreeSet::new(),
            explicit_not_reserved_words: BTreeSet::new(),
            reserved_words: default_reserved,
            context_sensitive_words: default_context,
            file_format_profile: crate::feature_rules::FileFormatProfile::DefaultDialect,
            recursive_check_policy: crate::feature_rules::RecursiveCheckPolicy::Enforced,
            memory_check_policy: crate::feature_rules::MemoryCheckPolicy::Disabled,
            dump_divisions_mask: crate::feature_rules::DumpDivisionsMask::NONE,
            dead_code_policy: crate::feature_rules::DeadCodePolicy::RemoveUnreachable,
            fast_compare_policy: crate::feature_rules::FastComparePolicy::Enabled,
            driver_flags: crate::feature_rules::DriverDialectFlags::default(),
            feature_rules: BTreeMap::new(),
        };
        apply_dialect_overrides(&mut cfg, dialect);
        cfg
    }

    /// Returns `true` when `-fref-mod-group-bounds` enables group-extent reference-modification bounds on subordinate items.
    #[must_use]
    pub fn ref_mod_group_bounds(&self) -> bool {
        matches!(
            self.feature_rules
                .get(&crate::feature_rules::FeatureRuleKey::RefModGroupBounds),
            Some(FeatureDisposition::Ok | FeatureDisposition::Warning)
        )
    }

    /// Updates `target_arch`, `target_os`, `data_model`, and `pointer_width` to match `triple`
    /// (`Ilp32` / `4`-byte pointers on `wasm32-*`, `Llp64` on `*-windows-*`, `Lp64` otherwise).
    ///
    /// # Arguments
    ///
    /// * `triple` - Target triple string (e.g. `"wasm32-wasip1"` or `"x86_64-pc-windows-msvc"`).
    pub fn apply_target_triple(&mut self, triple: &str) {
        self.target_arch = TargetArch::from_target_triple(triple);
        self.target_os = TargetOsFamily::from_target_triple(triple);
        self.data_model = TargetDataModel::from_target_triple(triple);
        self.pointer_width = self.data_model.pointer_byte_width();
    }

    /// Loads and applies a `.conf` configuration text buffer, resolving `include "..."` directives.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.conf` file text.
    /// * `path` - Logical or physical path of `text` (used for cycle detection and diagnostics).
    /// * `include_loader` - Callback returning the text of an `include "name"` target.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on syntax errors, unknown values, or `include` cycles.
    pub fn load_conf_text(
        &mut self,
        text: &str,
        path: &str,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let mut active_stack = BTreeSet::new();
        let mut saw_effective_rule = false;
        self.load_conf_inner(
            text,
            path,
            include_loader,
            &mut active_stack,
            &mut saw_effective_rule,
        )?;
        if !saw_effective_rule {
            return Err(CoblangError::ConfigLoad {
                path: std::path::PathBuf::from(path),
                line: coblang_common::LineNumber::ONE,
                message: format!(
                    "configuration file `{path}` is incomplete (no configuration values defined)"
                ),
            });
        }
        Ok(())
    }

    /// Recursive `.conf` parser carrying `active_stack` to detect circular `include` directives.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.conf` text.
    /// * `path` - File identifier for `text`.
    /// * `include_loader` - Callback resolving included `.conf` files.
    /// * `active_stack` - Set of currently open `.conf` paths.
    /// * `saw_effective_rule` - Tracks whether at least one setting or `include` was processed.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on circular includes or malformed entries.
    pub(super) fn load_conf_inner(
        &mut self,
        text: &str,
        path: &str,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
        active_stack: &mut BTreeSet<String>,
        saw_effective_rule: &mut bool,
    ) -> Result<()> {
        if !active_stack.insert(String::from(path)) {
            return Err(CoblangError::ConfigLoad {
                path: std::path::PathBuf::from(path),
                line: coblang_common::LineNumber::ONE,
                message: format!("recursive configuration include of `{path}`"),
            });
        }

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = strip_conf_comment(raw_line).trim();
            if trimmed.is_empty() {
                continue;
            }
            if matches!(trimmed, "include" | "includeif") {
                return Err(CoblangError::ConfigLoad {
                    path: std::path::PathBuf::from(path),
                    line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                    message: String::from("'include' without a value!"),
                });
            }
            let inc_parsed = trimmed
                .strip_prefix("includeif ")
                .or_else(|| trimmed.strip_prefix(INCLUDEIF_TAB))
                .map(|r| (true, r.trim()))
                .or_else(|| {
                    trimmed
                        .strip_prefix("include ")
                        .or_else(|| trimmed.strip_prefix(INCLUDE_TAB))
                        .map(|r| {
                            r.trim_start()
                                .strip_prefix("if-exists")
                                .map_or_else(|| (false, r.trim()), |after| (true, after.trim()))
                        })
                });
            if let Some((optional, raw_target)) = inc_parsed {
                let target = raw_target.trim_matches('"').trim_matches(SQ);
                if target.is_empty() {
                    return Err(CoblangError::ConfigLoad {
                        path: std::path::PathBuf::from(path),
                        line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                        message: String::from("'include' without a value!"),
                    });
                }
                *saw_effective_rule = true;
                match include_loader(target) {
                    Ok(child_text) => {
                        if child_text.is_empty()
                            && let Some(builtin) = Self::builtin_from_conf_filename(target)
                        {
                            *self = Self::for_dialect(builtin);
                        }
                        self.load_conf_inner(
                            &child_text,
                            target,
                            include_loader,
                            active_stack,
                            saw_effective_rule,
                        )?;
                    }
                    Err(err) => {
                        if !optional {
                            return Err(err);
                        }
                    }
                }
                continue;
            }
            let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
                return Err(CoblangError::ConfigLoad {
                    path: std::path::PathBuf::from(path),
                    line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                    message: format!("expected `key: value` entry, found `{trimmed}`"),
                });
            };
            let key_trimmed = raw_key.trim();
            if key_trimmed != "name" {
                *saw_effective_rule = true;
            }
            self.apply_conf_key_value(key_trimmed, raw_val.trim(), path, line_no)?;
        }

        active_stack.remove(path);
        Ok(())
    }

    /// Applies a single `key: value` configuration rule or `-cb_conf=key=value` CLI override.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `value` - Configuration value text.
    /// * `source_path` - File path or `"<cli>"` for error reporting.
    /// * `line` - 1-based line number inside `source_path`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if `key` has an invalid typed value.
    pub fn apply_conf_key_value(
        &mut self,
        key: &str,
        value: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        let lower_val = value
            .trim_matches('"')
            .trim_matches(SQ)
            .to_ascii_lowercase();
        match key {
            "name" => {
                self.profile_name = String::from(value.trim_matches('"').trim_matches(SQ));
                Ok(())
            }
            "tab-width" | "format" | "source-format" | "areacheck" | "text-column" => {
                self.apply_source_layout_key(key, &lower_val, value, source_path, line)
            }
            "word-length" => {
                let parsed = lower_val
                    .parse::<u16>()
                    .map_err(|_err| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_word_length = parsed;
                Ok(())
            }
            "literal-length" => {
                let parsed = lower_val
                    .parse::<u32>()
                    .map_err(|_err| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_literal_length = parsed;
                Ok(())
            }
            "pic-length" | "numeric-literal-length" => {
                let parsed = lower_val
                    .parse::<u8>()
                    .map_err(|_err| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_pic_digits = parsed;
                Ok(())
            }
            "reserved" => {
                self.apply_reserved_words_spec(value);
                Ok(())
            }
            "not-reserved" => {
                self.apply_not_reserved_words_spec(value);
                Ok(())
            }
            "not-register" => {
                self.apply_not_register_cli_flag(value);
                Ok(())
            }
            _ => self.apply_policy_or_feature_key(key, &lower_val, value, source_path, line),
        }
    }

    /// Applies source-format and column/tab layout `.conf` keys (`tab-width`, `format`, `areacheck`, `text-column`).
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
    pub(super) fn apply_source_layout_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "tab-width" => {
                let mut stops = Vec::new();
                for (idx, part) in lower_val.split(',').enumerate() {
                    let parsed = part
                        .trim()
                        .parse::<u8>()
                        .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
                    if parsed == 0 || parsed > 64 {
                        return Err(conf_err(source_path, line, key, raw_val));
                    }
                    if idx == 0 {
                        self.tab_width = parsed;
                    }
                    stops.push(parsed);
                }
                self.tab_stops = if stops.len() > 1 { stops } else { Vec::new() };
            }
            "format" | "source-format" => match lower_val {
                "fixed" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Fixed;
                    self.text_column = 72;
                    self.area_check = AreaCheckMode::Disabled;
                }
                "cobol60" | "cobol61" | "cobol61ext" | "cobol65" | "cobol68" | "cobol74"
                | "cobol85" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Cobol85;
                    self.text_column = 72;
                }
                "variable" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Variable;
                    self.text_column = 250;
                }
                "xcard" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::XCard;
                    self.text_column = 255;
                }
                "crt" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Crt;
                    self.text_column = 255;
                }
                "free" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = if self.base_dialect == Dialect::MicroFocus {
                        SourceFormatVariant::XOpen
                    } else {
                        SourceFormatVariant::IsoFree
                    };
                }
                "xopen" | "mf" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = SourceFormatVariant::XOpen;
                }
                "cobolx" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = SourceFormatVariant::CobolX;
                }
                "terminal" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = SourceFormatVariant::Terminal;
                }
                "auto" => {
                    self.source_format_override = Some(SourceFormat::Auto);
                    self.format_variant = SourceFormatVariant::Auto;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "areacheck" => match lower_val {
                "yes" | "true" | "warning" => self.area_check = AreaCheckMode::Warn,
                "error" => self.area_check = AreaCheckMode::Error,
                "no" | "false" | "disabled" => self.area_check = AreaCheckMode::Disabled,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                let parsed = lower_val
                    .parse::<u16>()
                    .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
                if parsed < 12 {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
                self.text_column = parsed;
            }
        }
        Ok(())
    }
}
