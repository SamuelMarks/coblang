//! Cohesive `values_and_expr` submodule for `cdf`.

use super::iso_directives::{
    handle_chevron_directive, handle_dollar_set_options, handle_elif, handle_else, handle_if,
    tokenize_cdf_words,
};
use super::vendor_directives::substitute_cdf_vars;
use super::{
    BranchActivity, CdfEnv, CdfValue, CondFrame, ControlDivState, DQ, LeapSecondMode,
    MAX_XFD_BODY_BYTES, MAX_XFD_DATE_FMT_BYTES, MAX_XFD_NAME_BYTES, PropagateMode, SQ,
};
use crate::format::{LineIndicator, NormalizedLine};
use coblang_common::{Dialect, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition, WarningGroup,
};
use std::collections::BTreeMap;

impl Default for CdfEnv {
    /// Returns an empty [`CdfEnv`] with permissive standalone defaults.
    fn default() -> Self {
        Self {
            vars: BTreeMap::new(),
            raw_tokens: BTreeMap::new(),
            external_params: BTreeMap::new(),
            saved_stack: Vec::new(),
            user_defined_keys: std::collections::BTreeSet::new(),
            define_constant_disp: FeatureDisposition::Ok,
            control_division_disp: FeatureDisposition::Ok,
            chevron_directive_disp: FeatureDisposition::Ok,
            leap_second: LeapSecondMode::Off,
            propagate: PropagateMode::Off,
            dialect_label: String::from("GnuCOBOL"),
            turn_records: Vec::new(),
            dpc_in_data_records: Vec::new(),
            display_messages: Vec::new(),
        }
    }
}

impl CdfEnv {
    /// Creates an empty [`CdfEnv`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Initializes a [`CdfEnv`] with pre-populated CLI `-D` definitions.
    ///
    /// # Arguments
    ///
    /// * `initial` - Slice of `(name, CdfValue)` pairs.
    #[must_use]
    pub fn with_defines(initial: &[(String, CdfValue)]) -> Self {
        Self::with_defines_and_env(initial, &[])
    }

    /// Initializes a [`CdfEnv`] with CLI `-D` definitions and ambient `(KEY, VALUE)` environment pairs.
    ///
    /// # Arguments
    ///
    /// * `initial` - Slice of CLI `-D` `(name, CdfValue)` pairs.
    /// * `env_vars` - Ambient compilation environment variables available to `AS PARAMETER`.
    #[must_use]
    pub fn with_defines_and_env(
        initial: &[(String, CdfValue)],
        env_vars: &[(String, String)],
    ) -> Self {
        let mut env = Self::new();
        env.vars.insert(String::from("P64"), CdfValue::DefinedUnit);
        for (k, v) in env_vars {
            if !k.is_empty() {
                env.external_params
                    .insert(k.to_ascii_uppercase(), parse_external_param_str(v));
            }
        }
        for (k, v) in initial {
            if k.is_empty() {
                continue;
            }
            let up = k.to_ascii_uppercase();
            if let Some(raw) = cdf_value_to_raw_token(v) {
                env.raw_tokens.insert(up.clone(), raw);
            }
            env.vars.insert(up.clone(), v.clone());
            env.external_params.insert(up.clone(), v.clone());
            env.user_defined_keys.insert(up);
        }
        env
    }

    /// Synchronizes target-architecture and pointer-width CDF compilation variables (`P64`, `P32`, `ILP32`,
    /// `WASM`, `WASM32`, `WASM64`, `WASI`) without overwriting explicit CLI `-D` definitions.
    ///
    /// # Arguments
    ///
    /// * `arch` - Target [`coblang_common::TargetArch`].
    /// * `os` - Target [`coblang_common::TargetOsFamily`].
    /// * `data_model` - Target [`coblang_common::TargetDataModel`].
    pub fn configure_target(
        &mut self,
        arch: coblang_common::TargetArch,
        os: coblang_common::TargetOsFamily,
        data_model: coblang_common::TargetDataModel,
    ) {
        for auto_key in [
            "P64",
            "%64-BIT-POINTER",
            "P32",
            "ILP32",
            "BIG-ENDIAN",
            "%BIG-ENDIAN",
            "LITTLE-ENDIAN",
            "%LITTLE-ENDIAN",
            "X86_64",
            "AARCH64",
            "S390X",
            "PPC64",
            "RISCV64",
            "I686",
            "ARMV7",
            "WASM",
            "WASM32",
            "WASM64",
            "WASI",
        ] {
            if !self.user_defined_keys.contains(auto_key) {
                self.vars.remove(auto_key);
            }
        }
        let mut set_auto = |key: &str| {
            if !self.user_defined_keys.contains(key) {
                self.vars.insert(String::from(key), CdfValue::DefinedUnit);
            }
        };
        match data_model.pointer_byte_width() {
            coblang_common::PointerByteWidth::Bytes8 => {
                set_auto("P64");
                set_auto("%64-BIT-POINTER");
            }
            coblang_common::PointerByteWidth::Bytes4 => set_auto("P32"),
        }
        if data_model == coblang_common::TargetDataModel::Ilp32 {
            set_auto("ILP32");
        }
        match arch.endianness() {
            coblang_common::TargetEndianness::Big => {
                set_auto("BIG-ENDIAN");
                set_auto("%BIG-ENDIAN");
            }
            coblang_common::TargetEndianness::Little => {
                set_auto("LITTLE-ENDIAN");
                set_auto("%LITTLE-ENDIAN");
            }
        }
        match arch {
            coblang_common::TargetArch::X86_64 => set_auto("X86_64"),
            coblang_common::TargetArch::Aarch64 => set_auto("AARCH64"),
            coblang_common::TargetArch::S390x => set_auto("S390X"),
            coblang_common::TargetArch::PowerPc64Le | coblang_common::TargetArch::PowerPc64 => {
                set_auto("PPC64");
            }
            coblang_common::TargetArch::Riscv64 => set_auto("RISCV64"),
            coblang_common::TargetArch::X86 => set_auto("I686"),
            coblang_common::TargetArch::Arm32 => set_auto("ARMV7"),
            coblang_common::TargetArch::Wasm32 => {
                set_auto("WASM");
                set_auto("WASM32");
            }
            coblang_common::TargetArch::Wasm64 => {
                set_auto("WASM");
                set_auto("WASM64");
            }
            coblang_common::TargetArch::Other => {}
        }
        if os == coblang_common::TargetOsFamily::Wasi {
            set_auto("WASI");
        }
    }

    /// Applies [`DialectConfig`] feature dispositions (`define-constant-directive`, `control-division`)
    /// and target-triple CDF compilation symbols (`P64` vs `P32`/`ILP32`/`WASM`/`WASI`).
    ///
    /// # Arguments
    ///
    /// * `dialect_cfg` - Active [`DialectConfig`].
    pub fn configure_dialect(&mut self, dialect_cfg: &DialectConfig) {
        self.configure_target(
            dialect_cfg.target_arch,
            dialect_cfg.target_os,
            dialect_cfg.data_model,
        );
        if !self.user_defined_keys.contains("%EBCDIC-MODE") {
            if dialect_cfg.internal_charset == coblang_diag::InternalCharsetMode::Ebcdic
                || dialect_cfg.exec_codepage.is_ebcdic()
            {
                self.vars
                    .insert(String::from("%EBCDIC-MODE"), CdfValue::DefinedUnit);
            } else {
                self.vars.remove("%EBCDIC-MODE");
            }
        }
        self.define_constant_disp = dialect_cfg
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::DefineConstantDirective)
            .copied()
            .unwrap_or(FeatureDisposition::Ok);
        self.control_division_disp = dialect_cfg
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::ControlDivision)
            .copied()
            .unwrap_or(FeatureDisposition::Unconformable);
        self.chevron_directive_disp = if dialect_cfg.is_strict_standard_cobol()
            && !dialect_cfg.is_cobc_flavor()
            && dialect_cfg.base_dialect.is_cobol85_or_earlier()
        {
            FeatureDisposition::Unconformable
        } else {
            FeatureDisposition::Ok
        };
        self.dialect_label = String::from(format_dialect_standard_name(dialect_cfg.base_dialect));
    }

    /// Queries the current [`CdfValue`] of `name` (case-insensitive).
    ///
    /// # Arguments
    ///
    /// * `name` - Variable identifier to inspect.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&CdfValue> {
        self.vars
            .get(&name.to_ascii_uppercase())
            .filter(|v| **v != CdfValue::Unset)
    }

    /// Queries the active raw replacement text of `name` from `>>DEFINE` / `$SET CONSTANT`.
    ///
    /// # Arguments
    ///
    /// * `name` - Variable identifier to inspect.
    #[must_use]
    pub fn lookup_raw_token(&self, name: &str) -> Option<&str> {
        self.raw_tokens
            .get(&name.to_ascii_uppercase())
            .map(String::as_str)
    }

    /// Sets or updates `name` in the active compilation variable table.
    ///
    /// # Arguments
    ///
    /// * `name` - Variable identifier.
    /// * `val` - New [`CdfValue`].
    pub fn set(&mut self, name: &str, val: CdfValue) {
        let up = name.to_ascii_uppercase();
        if let Some(raw) = cdf_value_to_raw_token(&val) {
            self.raw_tokens.insert(up.clone(), raw);
        } else {
            let _ignored = self.raw_tokens.remove(&up);
        }
        self.vars.insert(up, val);
    }

    /// Returns the active [`LeapSecondMode`] configured by `>>LEAP-SECOND`.
    #[must_use]
    pub const fn leap_second_mode(&self) -> LeapSecondMode {
        self.leap_second
    }

    /// Returns the active [`PropagateMode`] configured by `>>PROPAGATE`.
    #[must_use]
    pub const fn propagate_mode(&self) -> PropagateMode {
        self.propagate
    }
}

/// Formats a [`Dialect`] into `cobc`-compatible standard prose (`"GnuCOBOL"`, `"COBOL 2002"`, etc.).
///
/// # Arguments
///
/// * `dialect` - Active [`Dialect`].
#[must_use]
pub(super) const fn format_dialect_standard_name(dialect: Dialect) -> &'static str {
    dialect.display_label()
}

/// Converts a raw environment string value into a [`CdfValue`].
///
/// # Arguments
///
/// * `raw` - Raw environment variable string.
#[must_use]
pub(super) fn parse_external_param_str(raw: &str) -> CdfValue {
    raw.trim()
        .parse::<i128>()
        .map_or_else(|_| CdfValue::Text(String::from(raw)), CdfValue::Integer)
}

/// Formats a [`CdfValue`] as its raw COBOL token text for source-level constant substitution.
///
/// # Arguments
///
/// * `val` - Bound [`CdfValue`].
#[must_use]
pub(super) fn cdf_value_to_raw_token(val: &CdfValue) -> Option<String> {
    match val {
        CdfValue::Unset | CdfValue::DefinedUnit => None,
        CdfValue::Integer(n) => Some(n.to_string()),
        CdfValue::Text(s) => Some(format!(r#""{}""#, s.replace(DQ, r#""""#))),
    }
}

/// Evaluates CDF directives (`>>...`, `$SET`, `$DISPLAY`, `$XFD`, `*CONTROL`, `CONTROL DIVISION`) and filters lines.
///
/// # Arguments
///
/// * `lines` - Normalized source lines.
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`] receiving malformed directive diagnostics.
#[must_use]
pub fn process_cdf_lines(
    lines: &[NormalizedLine],
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) -> Vec<NormalizedLine> {
    let mut stack: Vec<CondFrame> = Vec::new();
    let mut out = Vec::with_capacity(lines.len());

    for line in lines {
        let trimmed = line.code.trim();
        let active = current_branch_active(&stack);

        if line.indicator == LineIndicator::VendorDirectiveDollar {
            let after_dollar = trimmed.strip_prefix('$').unwrap_or(trimmed).trim_start();
            handle_vendor_dollar_directive(after_dollar, line.span, active, &mut stack, env, sink);
            if active == BranchActivity::Active
                && after_dollar
                    .get(..3)
                    .is_some_and(|p| p.eq_ignore_ascii_case("SET"))
            {
                out.push(line.clone());
            }
            continue;
        }
        if let Some(directive_body) = trimmed.strip_prefix(">>") {
            if active == BranchActivity::Active
                && env.chevron_directive_disp == FeatureDisposition::Unconformable
            {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(line.span),
                    format!(
                        "compiler directive `>>` does not conform to {}",
                        env.dialect_label
                    ),
                ));
            }
            handle_chevron_directive(directive_body, line.span, active, &mut stack, env, sink);
            if active == BranchActivity::Active {
                let d_trim = directive_body.trim_start();
                let keep_for_parser = d_trim
                    .get(..11)
                    .is_some_and(|p| p.eq_ignore_ascii_case("COBOL-WORDS"))
                    || d_trim
                        .get(..15)
                        .is_some_and(|p| p.eq_ignore_ascii_case("CALL-CONVENTION"));
                if keep_for_parser {
                    out.push(line.clone());
                }
            }
            continue;
        }
        if active == BranchActivity::Active && is_cbl_control_directive(trimmed) {
            continue;
        }
        if active == BranchActivity::Active {
            if matches!(
                line.indicator,
                LineIndicator::CommentAsterisk
                    | LineIndicator::CommentSlashPageEject
                    | LineIndicator::FloatingComment
            ) || env.raw_tokens.is_empty()
            {
                out.push(line.clone());
            } else {
                let mut expanded = line.clone();
                expanded.code = substitute_cdf_vars(&line.code, &env.raw_tokens);
                out.push(expanded);
            }
        }
    }

    if let Some(last_line) = lines.last()
        && !stack.is_empty()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(last_line.span),
            String::from("unterminated `>>IF` or `>>EVALUATE` conditional compilation block"),
        ));
    }

    process_control_division(&out, env, sink)
}

/// Processes GCOS `CONTROL DIVISION` (`SUBSTITUTION SECTION` & `DEFAULT SECTION`) when present.
///
/// # Arguments
///
/// * `lines` - Active normalized lines after CDF filtering.
/// * `env` - Active [`CdfEnv`] carrying `control_division_disp` and `dialect_label`.
/// * `sink` - [`DiagnosticSink`] receiving conformance and `DEFAULT SECTION` diagnostics.
#[must_use]
pub(super) fn process_control_division(
    lines: &[NormalizedLine],
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) -> Vec<NormalizedLine> {
    let mut state = ControlDivState::Initial;
    let mut out = Vec::with_capacity(lines.len());

    for line in lines {
        if line.code.trim().is_empty() {
            out.push(line.clone());
            continue;
        }
        let words = leading_two_upper_words(&line.code);
        let pair = (words.0.as_str(), words.1.as_str());
        match state {
            ControlDivState::Initial => {
                if pair == ("CONTROL", "DIVISION") {
                    emit_control_division_disposition(env, line.span, sink);
                    state = ControlDivState::InControlHeader;
                } else {
                    state = ControlDivState::Done;
                    out.push(line.clone());
                }
            }
            ControlDivState::InControlHeader
            | ControlDivState::InSubstitutionSection
            | ControlDivState::InDefaultSection => {
                if pair.1 == "DIVISION"
                    && matches!(
                        pair.0,
                        "IDENTIFICATION" | "ID" | "ENVIRONMENT" | "DATA" | "PROCEDURE"
                    )
                {
                    state = ControlDivState::Done;
                    out.push(line.clone());
                } else if pair == ("SUBSTITUTION", "SECTION") {
                    state = ControlDivState::InSubstitutionSection;
                } else if pair == ("DEFAULT", "SECTION") {
                    state = ControlDivState::InDefaultSection;
                } else if state == ControlDivState::InSubstitutionSection
                    || (state == ControlDivState::InControlHeader && pair.0 == "REPLACE")
                {
                    out.push(line.clone());
                } else if state == ControlDivState::InDefaultSection
                    && matches!(pair.0, "ACCEPT" | "DISPLAY")
                {
                    sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::Unfinished,
                        Some(line.span),
                        format!("{} statement in DEFAULT SECTION is not implemented", pair.0),
                    ));
                }
            }
            ControlDivState::Done => out.push(line.clone()),
        }
    }
    out
}

/// Extracts the first two uppercase words (stripping trailing periods) from `code`.
///
/// # Arguments
///
/// * `code` - Normalized line code slice.
#[must_use]
pub(super) fn leading_two_upper_words(code: &str) -> (String, String) {
    let mut iter = code
        .split(|c: char| c.is_ascii_whitespace() || c == '.')
        .filter(|s| !s.is_empty());
    let first = iter.next().unwrap_or("").to_ascii_uppercase();
    let second = iter.next().unwrap_or("").to_ascii_uppercase();
    (first, second)
}

/// Emits dialect conformance diagnostics for `CONTROL DIVISION` according to `env.control_division_disp`.
///
/// # Arguments
///
/// * `env` - Active [`CdfEnv`].
/// * `span` - `CONTROL DIVISION` header [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn emit_control_division_disposition(
    env: &CdfEnv,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match env.control_division_disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => {}
        FeatureDisposition::Unconformable | FeatureDisposition::Error => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!("CONTROL DIVISION does not conform to {}", env.dialect_label),
            ));
        }
        FeatureDisposition::Archaic => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0001Archaic,
                WarningGroup::Obsolete,
                Some(span),
                format!("CONTROL DIVISION is archaic in {}", env.dialect_label),
            ));
        }
        FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                format!("CONTROL DIVISION is obsolete in {}", env.dialect_label),
            ));
        }
        FeatureDisposition::Warning => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("CONTROL DIVISION used"),
            ));
        }
    }
}

/// Returns whether the innermost conditional compilation branch is active.
///
/// # Arguments
///
/// * `stack` - Active conditional frame stack.
#[must_use]
pub(super) const fn current_branch_active(stack: &[CondFrame]) -> BranchActivity {
    match stack.last().copied() {
        None => BranchActivity::Active,
        Some(CondFrame::If { current_active, .. } | CondFrame::Evaluate { current_active, .. }) => {
            current_active
        }
    }
}

/// Checks for IBM `*CONTROL` or `*CBL` compiler-option lines in code flow.
///
/// # Arguments
///
/// * `trimmed` - Trimmed code line.
#[must_use]
pub(super) fn is_cbl_control_directive(trimmed: &str) -> bool {
    let upper = trimmed.to_ascii_uppercase();
    upper.starts_with("*CONTROL ")
        || upper == "*CONTROL"
        || upper.starts_with("*CBL ")
        || upper == "*CBL"
}

/// Processes `$IF` / `$ELIF` / `$ELSE` / `$END` conditional compilation and `$SET` / `$DISPLAY` / `$XFD` vendor directives.
///
/// # Arguments
///
/// * `trimmed` - Trimmed directive text following `$`.
/// * `span` - Directive [`SourceSpan`].
/// * `active` - Current [`BranchActivity`].
/// * `stack` - Conditional nesting stack.
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn handle_vendor_dollar_directive(
    trimmed: &str,
    span: SourceSpan,
    active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let kw_len = trimmed
        .find(|c: char| !c.is_ascii_alphabetic() && c != '-')
        .unwrap_or(trimmed.len());
    let kw = trimmed.get(..kw_len).unwrap_or("").to_ascii_uppercase();
    let rest = trimmed.get(kw_len..).unwrap_or("").trim();

    match kw.as_str() {
        "IF" => handle_if(rest.trim_end_matches('.'), span, active, stack, env, sink),
        "ELIF" | "ELSE-IF" => handle_elif(rest.trim_end_matches('.'), span, stack, env, sink),
        "ELSE" => handle_else(span, stack, sink),
        "END" | "END-IF" => {
            if !matches!(stack.pop(), Some(CondFrame::If { .. })) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("unmatched `$END` directive"),
                ));
            }
        }
        _ if active == BranchActivity::Inactive => {}
        "DISPLAY" => {
            env.display_messages
                .push(String::from(rest.trim_matches(DQ).trim_matches(SQ)));
        }
        "XFD" => validate_xfd_directive(trimmed, rest, span, sink),
        "SET" => handle_dollar_set_options(rest, span, env, sink),
        _ => {}
    }
}

/// Validates `$XFD` directive total length (`<= 72`) and `DATE "..."` format length (`<= 31`).
///
/// # Arguments
///
/// * `full_trimmed` - Full text following `$` (`"XFD ..."`).
/// * `rest` - Arguments following `XFD`.
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
pub(super) fn validate_xfd_directive(
    full_trimmed: &str,
    rest: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let tokens = tokenize_cdf_words(rest);
    if tokens
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("DATE"))
        && let Some(fmt_tok) = tokens.get(1)
    {
        let unquoted = fmt_tok.trim_matches(DQ).trim_matches(SQ);
        if unquoted.len() > MAX_XFD_DATE_FMT_BYTES {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                String::from("DATE format too long"),
            ));
            return;
        }
    }
    let name_overlong = rest
        .split_whitespace()
        .find_map(|w| {
            let (k, v) = w.split_once('=')?;
            k.eq_ignore_ascii_case("NAME").then_some(v.len())
        })
        .is_some_and(|len| len > MAX_XFD_NAME_BYTES);

    if name_overlong || full_trimmed.len() > MAX_XFD_BODY_BYTES {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("XFD directive too long"),
        ));
    }
}
