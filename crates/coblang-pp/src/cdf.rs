//! ISO COBOL Compiler Directing Facility (`>>DEFINE`, `>>IF`, `>>EVALUATE`, `>>TURN`, `CONTROL DIVISION`, `$SET`, `$XFD`).

use std::collections::BTreeMap;

use coblang_common::{Dialect, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, DpcInDataMode, FeatureDisposition,
    WarningGroup,
};

use crate::format::{LineIndicator, NormalizedLine};

/// Double-quote character (`0x22`).
const DQ: char = '"';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';
/// Maximum total byte length of a `$XFD` directive body (`72`).
const MAX_XFD_BODY_BYTES: usize = 72;
/// Maximum byte length of a `$XFD NAME=<ident>` field name (`63`).
const MAX_XFD_NAME_BYTES: usize = 63;
/// Maximum byte length of a `$XFD DATE "<fmt>"` format mask (`31`).
const MAX_XFD_DATE_FMT_BYTES: usize = 31;

/// Compile-time value bound to a `>>DEFINE` or `$SET CONSTANT` compilation variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdfValue {
    /// Explicitly undefined (`>>DEFINE name AS OFF` or unbound `PARAMETER`).
    Unset,
    /// Defined without an explicit value (`-DFOO` or `>>DEFINE FOO`).
    DefinedUnit,
    /// Signed integer constant (`>>DEFINE VER AS 2023`).
    Integer(i128),
    /// String literal constant (`>>DEFINE ENV AS "PROD"`).
    Text(String),
}

/// Exception-checking toggle recorded from `>>TURN ec-name CHECKING ON/OFF`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TurnCheckingState {
    /// Runtime checking disabled (`CHECKING OFF`).
    Disabled,
    /// Runtime checking enabled without location metadata (`CHECKING ON`).
    Enabled,
    /// Runtime checking enabled with source location (`CHECKING ON WITH LOCATION`).
    EnabledWithLocation,
}

/// Scoped `>>TURN` exception directive captured during preprocessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnDirectiveRecord {
    /// Canonical uppercase `EC-*` exception name(s).
    pub exception_names: Vec<String>,
    /// Requested checking state.
    pub state: TurnCheckingState,
    /// Directive span where `>>TURN` appeared.
    pub span: SourceSpan,
}

/// Scoped `$SET DPC-IN-DATA` directive captured during preprocessing (`Milestone M20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpcInDataRecord {
    /// Requested `DPC-IN-DATA` mode (`None`, `Xml`, `Json`, or `All`).
    pub mode: DpcInDataMode,
    /// Directive span where `$SET DPC-IN-DATA` appeared.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2002 `>>LEAP-SECOND [ON | OFF]` state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LeapSecondMode {
    /// Leap-second time accounting disabled (`>>LEAP-SECOND OFF`, default).
    #[default]
    Off,
    /// Leap-second time accounting enabled (`>>LEAP-SECOND [ON]`).
    On,
}

/// ISO/IEC 1989:2002 `>>PROPAGATE [ON | OFF]` exception propagation state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PropagateMode {
    /// Automatic exception propagation disabled (`>>PROPAGATE OFF`, default).
    #[default]
    Off,
    /// Automatic exception propagation enabled (`>>PROPAGATE [ON]`).
    On,
}

/// Saved snapshot entry pushed by `>>PUSH` and restored by `>>POP`.
type CdfSavedFrame = (
    BTreeMap<String, CdfValue>,
    BTreeMap<String, String>,
    LeapSecondMode,
    PropagateMode,
);

/// Mutable state for ISO CDF variables, `>>PUSH`/`>>POP` stacks, and `>>TURN` records.
#[derive(Debug, Clone)]
pub struct CdfEnv {
    /// Active compilation variable table keyed by uppercase identifier.
    vars: BTreeMap<String, CdfValue>,
    /// Active raw replacement text for `>>DEFINE` / `$SET CONSTANT` variables.
    raw_tokens: BTreeMap<String, String>,
    /// External `-D` / environment parameter table queried by `>>DEFINE ... AS PARAMETER`.
    external_params: BTreeMap<String, CdfValue>,
    /// Saved variable and directive snapshots pushed by `>>PUSH`.
    saved_stack: Vec<CdfSavedFrame>,
    /// Uppercase variable names explicitly supplied via CLI `-D` definitions (preserved across target switches).
    user_defined_keys: std::collections::BTreeSet<String>,
    /// Active dialect disposition for `>>DEFINE CONSTANT` (`define-constant-directive`).
    define_constant_disp: FeatureDisposition,
    /// Active dialect disposition for `CONTROL DIVISION` (`control-division`).
    control_division_disp: FeatureDisposition,
    /// Active dialect disposition for ISO-2002+ `>>` compiler directives.
    chevron_directive_disp: FeatureDisposition,
    /// Active `>>LEAP-SECOND` mode.
    leap_second: LeapSecondMode,
    /// Active `>>PROPAGATE` mode.
    propagate: PropagateMode,
    /// Human-readable standard label for dialect conformance diagnostics.
    dialect_label: String,
    /// Ordered log of `>>TURN` directives encountered in active compilation branches.
    pub turn_records: Vec<TurnDirectiveRecord>,
    /// Ordered log of `$SET DPC-IN-DATA` directives encountered in active compilation branches.
    pub dpc_in_data_records: Vec<DpcInDataRecord>,
    /// Compile-time messages emitted by `>>DISPLAY` and `$DISPLAY`.
    pub display_messages: Vec<String>,
}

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
const fn format_dialect_standard_name(dialect: Dialect) -> &'static str {
    dialect.display_label()
}

/// Converts a raw environment string value into a [`CdfValue`].
///
/// # Arguments
///
/// * `raw` - Raw environment variable string.
#[must_use]
fn parse_external_param_str(raw: &str) -> CdfValue {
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
fn cdf_value_to_raw_token(val: &CdfValue) -> Option<String> {
    match val {
        CdfValue::Unset | CdfValue::DefinedUnit => None,
        CdfValue::Integer(n) => Some(n.to_string()),
        CdfValue::Text(s) => Some(format!(r#""{}""#, s.replace(DQ, r#""""#))),
    }
}

/// Conditional frame on the `>>IF` / `>>EVALUATE` nesting stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CondFrame {
    /// `>>IF` block (`parent_active`, `matched_any`, `current_active`).
    If {
        /// Whether enclosing outer blocks are active.
        parent_active: BranchActivity,
        /// Whether a prior `>>IF` / `>>ELIF` arm already matched.
        matched_any: BranchMatchState,
        /// Whether lines in the current arm should be emitted.
        current_active: BranchActivity,
    },
    /// `>>EVALUATE` block (`parent_active`, `subject`, `matched_any`, `current_active`).
    Evaluate {
        /// Whether enclosing outer blocks are active.
        parent_active: BranchActivity,
        /// Evaluated integer/boolean subject (`1` for `TRUE`).
        subject: i128,
        /// Whether a prior `>>WHEN` arm already matched.
        matched_any: BranchMatchState,
        /// Whether lines in the current `>>WHEN` arm should be emitted.
        current_active: BranchActivity,
    },
}

/// Strongly-typed conditional branch emission state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchActivity {
    /// Emit lines inside this branch.
    Active,
    /// Elide lines inside this branch.
    Inactive,
}

/// Strongly-typed latch recording whether any arm of `>>IF` / `>>EVALUATE` has matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchMatchState {
    /// No arm has matched yet.
    Unmatched,
    /// An arm has already matched.
    Matched,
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

/// Active state while scanning an optional GCOS `CONTROL DIVISION` header before `IDENTIFICATION DIVISION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlDivState {
    /// Before seeing any division header.
    Initial,
    /// Inside `CONTROL DIVISION.` before any section header.
    InControlHeader,
    /// Inside `SUBSTITUTION SECTION.` (retaining `REPLACE` statements).
    InSubstitutionSection,
    /// Inside `DEFAULT SECTION.` (diagnosing unimplemented `ACCEPT`/`DISPLAY` clauses).
    InDefaultSection,
    /// Past `IDENTIFICATION DIVISION` / normal program body.
    Done,
}

/// Processes GCOS `CONTROL DIVISION` (`SUBSTITUTION SECTION` & `DEFAULT SECTION`) when present.
///
/// # Arguments
///
/// * `lines` - Active normalized lines after CDF filtering.
/// * `env` - Active [`CdfEnv`] carrying `control_division_disp` and `dialect_label`.
/// * `sink` - [`DiagnosticSink`] receiving conformance and `DEFAULT SECTION` diagnostics.
#[must_use]
fn process_control_division(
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
fn leading_two_upper_words(code: &str) -> (String, String) {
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
fn emit_control_division_disposition(env: &CdfEnv, span: SourceSpan, sink: &mut DiagnosticSink) {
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
const fn current_branch_active(stack: &[CondFrame]) -> BranchActivity {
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
fn is_cbl_control_directive(trimmed: &str) -> bool {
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
fn handle_vendor_dollar_directive(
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
fn validate_xfd_directive(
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

/// Parses an optional level argument following `$SET SSRANGE` and records the corresponding `>>TURN` masks.
///
/// # Arguments
///
/// * `tokens` - Uppercase `$SET` option tokens.
/// * `idx` - Mutable cursor into `tokens` (advanced when a level argument is consumed).
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
fn apply_dollar_set_ssrange(
    tokens: &[String],
    idx: &mut usize,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let mut mode = coblang_common::SsrangeMode::Level2;
    if let Some(arg_tok) = tokens.get(*idx + 1).map(String::as_str)
        && !is_known_dollar_set_keyword(arg_tok)
    {
        if let Some(parsed_mode) = coblang_common::SsrangeMode::parse_directive_option(arg_tok) {
            mode = parsed_mode;
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(span),
                format!("invalid SSRANGE directive option `{arg_tok}`"),
            ));
        }
        *idx += 1;
    }
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: vec![String::from("EC-BOUND-FATAL")],
        state: TurnCheckingState::EnabledWithLocation,
        span,
    });
    let (zero_state, grp_state) = match mode {
        coblang_common::SsrangeMode::Level1 => {
            (TurnCheckingState::Disabled, TurnCheckingState::Enabled)
        }
        coblang_common::SsrangeMode::Level3 => {
            (TurnCheckingState::Enabled, TurnCheckingState::Disabled)
        }
        coblang_common::SsrangeMode::Off | coblang_common::SsrangeMode::Level2 => {
            (TurnCheckingState::Disabled, TurnCheckingState::Disabled)
        }
    };
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: vec![String::from("SSRANGE-ZERO-LENGTH")],
        state: zero_state,
        span,
    });
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: vec![String::from("SSRANGE-GROUP-BOUNDS")],
        state: grp_state,
        span,
    });
}

/// Processes `$SET ...` options (`CONSTANT`, `SSRANGE`, `BOUND`, `DPC-IN-DATA`, `ODOSLIDE`).
///
/// # Arguments
///
/// * `rest` - Arguments following `$SET`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
fn handle_dollar_set_options(
    rest: &str,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let words = tokenize_cdf_words(rest);
    if words
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("CONSTANT"))
    {
        handle_set_constant(words.get(1..).unwrap_or(&[]), span, env, sink);
        return;
    }

    let tokens: Vec<String> = rest
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '=' | '(' | ')' | DQ | SQ))
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    let mut idx = 0;
    while let Some(tok) = tokens.get(idx).map(String::as_str) {
        match tok {
            "SSRANGE" => apply_dollar_set_ssrange(&tokens, &mut idx, span, env, sink),
            "BOUND" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("EC-BOUND-FATAL")],
                state: TurnCheckingState::EnabledWithLocation,
                span,
            }),
            "NOBOUND" | "NO-BOUND" | "NOSSRANGE" | "NO-SSRANGE" => {
                _ = coblang_common::SsrangeMode::Off;
                env.turn_records.push(TurnDirectiveRecord {
                    exception_names: vec![
                        String::from("EC-BOUND-FATAL"),
                        String::from("SSRANGE-GROUP-BOUNDS"),
                    ],
                    state: TurnCheckingState::Disabled,
                    span,
                });
            }
            "DPC-IN-DATA" => {
                if let Some(val_tok) = tokens.get(idx + 1)
                    && let Some(mode) = DpcInDataMode::parse_token(val_tok)
                {
                    env.dpc_in_data_records.push(DpcInDataRecord { mode, span });
                    idx += 1;
                }
            }
            "NO-DPC-IN-DATA" | "NODPC-IN-DATA" => {
                env.dpc_in_data_records.push(DpcInDataRecord {
                    mode: DpcInDataMode::None,
                    span,
                });
            }
            "ODOSLIDE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("ODOSLIDE")],
                state: TurnCheckingState::Enabled,
                span,
            }),
            "NOODOSLIDE" | "NO-ODOSLIDE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("ODOSLIDE")],
                state: TurnCheckingState::Disabled,
                span,
            }),
            "TRACE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("COB-TRACE")],
                state: TurnCheckingState::Enabled,
                span,
            }),
            "NOTRACE" | "NO-TRACE" => env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("COB-TRACE")],
                state: TurnCheckingState::Disabled,
                span,
            }),
            _ => {}
        }
        idx += 1;
    }
}

/// Binds `$SET CONSTANT name [AS] literal` or `>>SET CONSTANT name [AS] literal` if not already set.
///
/// # Arguments
///
/// * `tail` - Quote-preserving tokens following `CONSTANT`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
fn handle_set_constant(
    tail: &[String],
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let Some(name) = tail.first() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("missing constant name in `SET CONSTANT` directive"),
        ));
        return;
    };
    let mut pos = 1_usize;
    if tail
        .get(pos)
        .is_some_and(|w| w.eq_ignore_ascii_case("AS") || w == "=")
    {
        pos += 1;
    }
    let Some(val_tok) = tail.get(pos) else {
        return;
    };
    if env.get(name).is_some() {
        return;
    }
    bind_literal_token_to_env(name, val_tok, env);
}

/// Checks whether `tok` is a standalone `$SET` keyword rather than an argument to `SSRANGE`.
///
/// # Arguments
///
/// * `tok` - Uppercased `$SET` token.
#[must_use]
fn is_known_dollar_set_keyword(tok: &str) -> bool {
    matches!(
        tok,
        "BOUND"
            | "NOBOUND"
            | "NO-BOUND"
            | "SSRANGE"
            | "NOSSRANGE"
            | "NO-SSRANGE"
            | "DPC-IN-DATA"
            | "NO-DPC-IN-DATA"
            | "NODPC-IN-DATA"
            | "ODOSLIDE"
            | "SOURCEFORMAT"
    )
}

/// Splits a CDF directive tail into tokens while keeping quoted literals (`"..."` / `'...'`) intact.
///
/// # Arguments
///
/// * `input` - Raw directive argument text.
#[must_use]
fn tokenize_cdf_words(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut i = 0_usize;
    while let Some(&(start_b, ch)) = chars.get(i) {
        if ch.is_whitespace() || ch == '(' || ch == ')' {
            i += 1;
            continue;
        }
        if ch == DQ || ch == SQ {
            let quote = ch;
            i += 1;
            while let Some(&(_, c)) = chars.get(i) {
                i += 1;
                if c == quote {
                    if chars.get(i).is_some_and(|p| p.1 == quote) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            let end_b = chars.get(i).map_or(input.len(), |p| p.0);
            tokens.push(String::from(input.get(start_b..end_b).unwrap_or("")));
            continue;
        }
        i += 1;
        while let Some(&(_, c)) = chars.get(i) {
            if c.is_whitespace() || c == '(' || c == ')' || c == DQ || c == SQ {
                break;
            }
            i += 1;
        }
        let end_b = chars.get(i).map_or(input.len(), |p| p.0);
        tokens.push(String::from(input.get(start_b..end_b).unwrap_or("")));
    }
    tokens
}

/// Dispatches a `>>...` CDF directive line.
///
/// # Arguments
///
/// * `body` - Text immediately following `>>`.
/// * `span` - Directive [`SourceSpan`].
/// * `active` - Current [`BranchActivity`].
/// * `stack` - Conditional nesting stack.
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - Diagnostic sink.
fn handle_chevron_directive(
    body: &str,
    span: SourceSpan,
    active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let had_lead_space = body.starts_with(char::is_whitespace);
    let clean_body = body.trim();
    let mut parts = clean_body.splitn(2, char::is_whitespace);
    let raw_kw = parts.next().unwrap_or("");
    let kw = raw_kw.to_ascii_uppercase();
    let rest = parts.next().unwrap_or("").trim().trim_end_matches('.');

    match kw.as_str() {
        "IF" => handle_if(rest, span, active, stack, env, sink),
        "ELIF" | "ELSE-IF" => handle_elif(rest, span, stack, env, sink),
        "ELSE" => handle_else(span, stack, sink),
        "END-IF" => {
            if !matches!(stack.pop(), Some(CondFrame::If { .. })) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("unmatched `>>END-IF` directive"),
                ));
            }
        }
        "EVALUATE" => handle_evaluate(rest, active, stack, env),
        "WHEN" => handle_when(rest, span, stack, env, sink),
        "END-EVALUATE" => {
            if !matches!(stack.pop(), Some(CondFrame::Evaluate { .. })) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("unmatched `>>END-EVALUATE` directive"),
                ));
            }
        }
        _ if active == BranchActivity::Inactive => {}
        _ => handle_active_chevron_directive((&kw, raw_kw, had_lead_space), rest, span, env, sink),
    }
}

/// Executes non-branching `>>...` directives inside an active conditional branch.
///
/// # Arguments
///
/// * `kw_info` - `(uppercase_kw, raw_kw, had_leading_space)` tuple following `>>`.
/// * `rest` - Directive tail text with trailing `.` stripped.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
fn handle_active_chevron_directive(
    kw_info: (&str, &str, bool),
    rest: &str,
    span: SourceSpan,
    env: &mut CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let (kw, raw_kw, had_lead_space) = kw_info;
    match kw {
        "DEFINE" => handle_define(rest, span, env, sink),
        "SET" => handle_dollar_set_options(rest, span, env, sink),
        "TURN" => handle_turn(rest, span, env, sink),
        "PUSH" => env.saved_stack.push((
            env.vars.clone(),
            env.raw_tokens.clone(),
            env.leap_second,
            env.propagate,
        )),
        "POP" => {
            if let Some((prev_vars, prev_raw, prev_leap, prev_prop)) = env.saved_stack.pop() {
                env.vars = prev_vars;
                env.raw_tokens = prev_raw;
                env.leap_second = prev_leap;
                env.propagate = prev_prop;
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    String::from("`>>POP` with empty `>>PUSH` stack"),
                ));
            }
        }
        "LEAP-SECOND" => {
            if let Some(enabled) = parse_iso_on_off_arg("LEAP-SECOND", rest, span, sink) {
                env.leap_second = if enabled {
                    LeapSecondMode::On
                } else {
                    LeapSecondMode::Off
                };
            }
        }
        "PROPAGATE" => {
            if let Some(enabled) = parse_iso_on_off_arg("PROPAGATE", rest, span, sink) {
                env.propagate = if enabled {
                    PropagateMode::On
                } else {
                    PropagateMode::Off
                };
            }
        }
        "DISPLAY" => env
            .display_messages
            .push(String::from(rest.trim_matches(DQ).trim_matches(SQ))),
        "REF-MOD-ZERO-LENGTH" => {
            let state = if rest.trim().eq_ignore_ascii_case("OFF") {
                TurnCheckingState::Disabled
            } else {
                TurnCheckingState::Enabled
            };
            env.turn_records.push(TurnDirectiveRecord {
                exception_names: vec![String::from("REF-MOD-ZERO-LENGTH")],
                state,
                span,
            });
        }
        "IMP" => handle_imp_directive(rest, span, sink),
        "CALL-CONVENTION" | "PAGE" | "LISTING" | "COBOL-WORDS" => {}
        other => {
            if env.dialect_label == "GnuCOBOL" || raw_kw.starts_with('>') {
                let shown = if had_lead_space {
                    format!(">> {raw_kw}")
                } else {
                    format!(">>{raw_kw}")
                };
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(span),
                    format!("ignoring invalid directive: '{shown}'"),
                ));
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    format!("unknown compiler directive `>>{other}`"),
                ));
            }
        }
    }
}

/// Parses the optional `[ON | OFF]` operand of an ISO `>>LEAP-SECOND` or `>>PROPAGATE` directive.
///
/// # Arguments
///
/// * `directive` - Canonical directive keyword (`"LEAP-SECOND"` or `"PROPAGATE"`).
/// * `rest` - Trimmed directive tail text.
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - Mutable [`DiagnosticSink`].
fn parse_iso_on_off_arg(
    directive: &str,
    rest: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> Option<bool> {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("ON") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("OFF") {
        Some(false)
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            format!("invalid `>>{directive}` argument `{trimmed}`; expected `ON` or `OFF`"),
        ));
        None
    }
}

/// Validates `>>IMP ...` directives (including `>>IMP INCLUDE "file.h"` / `<file.h>`).
///
/// # Arguments
///
/// * `rest` - Arguments following `>>IMP`.
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
fn handle_imp_directive(rest: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
    let words = tokenize_cdf_words(rest);
    if words
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("INCLUDE"))
        && words.get(1).is_none()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("invalid IMP INCLUDE directive"),
        ));
    }
}

/// Pushes a new `>>IF` frame onto `stack`.
///
/// # Arguments
///
/// * `expr` - Conditional expression text.
/// * `span` - Directive [`SourceSpan`].
/// * `parent_active` - Enclosing [`BranchActivity`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
fn handle_if(
    expr: &str,
    span: SourceSpan,
    parent_active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) {
    if parent_active == BranchActivity::Inactive {
        stack.push(CondFrame::If {
            parent_active: BranchActivity::Inactive,
            matched_any: BranchMatchState::Matched,
            current_active: BranchActivity::Inactive,
        });
        return;
    }
    let cond = eval_cdf_bool_expr(expr, span, env, sink);
    stack.push(CondFrame::If {
        parent_active: BranchActivity::Active,
        matched_any: if cond {
            BranchMatchState::Matched
        } else {
            BranchMatchState::Unmatched
        },
        current_active: if cond {
            BranchActivity::Active
        } else {
            BranchActivity::Inactive
        },
    });
}

/// Updates the top `>>IF` frame for `>>ELIF`.
///
/// # Arguments
///
/// * `expr` - Conditional expression text.
/// * `span` - Directive [`SourceSpan`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
fn handle_elif(
    expr: &str,
    span: SourceSpan,
    stack: &mut [CondFrame],
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let Some(CondFrame::If {
        parent_active,
        matched_any,
        current_active,
    }) = stack.last_mut()
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("`>>ELIF` outside of `>>IF` block"),
        ));
        return;
    };
    if *parent_active == BranchActivity::Inactive || *matched_any == BranchMatchState::Matched {
        *current_active = BranchActivity::Inactive;
        return;
    }
    if eval_cdf_bool_expr(expr, span, env, sink) {
        *matched_any = BranchMatchState::Matched;
        *current_active = BranchActivity::Active;
    } else {
        *current_active = BranchActivity::Inactive;
    }
}

/// Updates the top `>>IF` frame for `>>ELSE`.
///
/// # Arguments
///
/// * `span` - Directive [`SourceSpan`].
/// * `stack` - Conditional stack.
/// * `sink` - Diagnostic sink.
fn handle_else(span: SourceSpan, stack: &mut [CondFrame], sink: &mut DiagnosticSink) {
    let Some(CondFrame::If {
        parent_active,
        matched_any,
        current_active,
    }) = stack.last_mut()
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("`>>ELSE` outside of `>>IF` block"),
        ));
        return;
    };
    if *parent_active == BranchActivity::Active && *matched_any == BranchMatchState::Unmatched {
        *matched_any = BranchMatchState::Matched;
        *current_active = BranchActivity::Active;
    } else {
        *current_active = BranchActivity::Inactive;
    }
}

/// Pushes a new `>>EVALUATE` frame onto `stack`.
///
/// # Arguments
///
/// * `rest` - Subject expression (`TRUE` or integer/variable).
/// * `parent_active` - Enclosing [`BranchActivity`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
fn handle_evaluate(
    rest: &str,
    parent_active: BranchActivity,
    stack: &mut Vec<CondFrame>,
    env: &CdfEnv,
) {
    let subj = if rest.eq_ignore_ascii_case("TRUE") {
        1
    } else {
        eval_cdf_int_atom(rest, env)
    };
    stack.push(CondFrame::Evaluate {
        parent_active,
        subject: subj,
        matched_any: BranchMatchState::Unmatched,
        current_active: BranchActivity::Inactive,
    });
}

/// Updates the top `>>EVALUATE` frame for `>>WHEN`.
///
/// # Arguments
///
/// * `rest` - `OTHER` or condition/value expression.
/// * `span` - Directive [`SourceSpan`].
/// * `stack` - Conditional stack.
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
fn handle_when(
    rest: &str,
    span: SourceSpan,
    stack: &mut [CondFrame],
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) {
    let Some(CondFrame::Evaluate {
        parent_active,
        subject,
        matched_any,
        current_active,
    }) = stack.last_mut()
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("`>>WHEN` outside of `>>EVALUATE` block"),
        ));
        return;
    };
    if *parent_active == BranchActivity::Inactive || *matched_any == BranchMatchState::Matched {
        *current_active = BranchActivity::Inactive;
        return;
    }
    let matches = if rest.eq_ignore_ascii_case("OTHER") {
        true
    } else {
        eval_cdf_int_atom(rest, env) == *subject
    };
    if matches {
        *matched_any = BranchMatchState::Matched;
        *current_active = BranchActivity::Active;
    } else {
        *current_active = BranchActivity::Inactive;
    }
}

/// Checks `env.define_constant_disp` for `>>DEFINE CONSTANT`, returning `false` when unconformable.
///
/// # Arguments
///
/// * `env` - Active [`CdfEnv`].
/// * `span` - Directive [`SourceSpan`].
/// * `sink` - [`DiagnosticSink`].
fn check_define_constant_allowed(
    env: &CdfEnv,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    match env.define_constant_disp {
        FeatureDisposition::Ok | FeatureDisposition::Ignore => true,
        FeatureDisposition::Unconformable | FeatureDisposition::Error => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    ">> DEFINE CONSTANT var does not conform to {}",
                    env.dialect_label
                ),
            ));
            false
        }
        FeatureDisposition::Archaic => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0001Archaic,
                WarningGroup::Obsolete,
                Some(span),
                format!(">> DEFINE CONSTANT var is archaic in {}", env.dialect_label),
            ));
            true
        }
        FeatureDisposition::Obsolete => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0002Obsolete,
                WarningGroup::Obsolete,
                Some(span),
                format!(
                    ">> DEFINE CONSTANT var is obsolete in {}",
                    env.dialect_label
                ),
            ));
            true
        }
        FeatureDisposition::Warning => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from(">> DEFINE CONSTANT var used"),
            ));
            true
        }
    }
}

/// Parses `>>DEFINE [CONSTANT] name [AS] {literal | PARAMETER | OFF} [OVERRIDE]`.
///
/// # Arguments
///
/// * `rest` - Arguments following `>>DEFINE`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - Diagnostic sink.
fn handle_define(rest: &str, span: SourceSpan, env: &mut CdfEnv, sink: &mut DiagnosticSink) {
    let words = tokenize_cdf_words(rest);
    let mut pos = 0_usize;
    let has_constant = words
        .get(pos)
        .is_some_and(|w| w.eq_ignore_ascii_case("CONSTANT"));
    if has_constant {
        pos += 1;
    }
    let Some(name) = words.get(pos) else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("missing variable name in `>>DEFINE`"),
        ));
        return;
    };
    pos += 1;
    let has_as = words.get(pos).is_some_and(|w| w.eq_ignore_ascii_case("AS"));
    if has_as {
        pos += 1;
    }
    if has_constant && !has_as && !check_define_constant_allowed(env, span, sink) {
        return;
    }

    let override_mode = if words
        .last()
        .is_some_and(|w| w.eq_ignore_ascii_case("OVERRIDE"))
    {
        DefineOverrideMode::OverrideExisting
    } else {
        DefineOverrideMode::PreserveExisting
    };
    let val_tok = words.get(pos).map(String::as_str);

    if val_tok.is_some_and(|w| w.eq_ignore_ascii_case("PARAMETER")) {
        apply_define_parameter(name, override_mode, env);
        return;
    }

    if val_tok.is_some_and(|w| w.eq_ignore_ascii_case("OFF")) {
        env.set(name, CdfValue::Unset);
        return;
    }

    if env.get(name).is_some() && override_mode == DefineOverrideMode::PreserveExisting {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            format!("duplicate DEFINE directive '{name}'"),
        ));
        return;
    }

    match val_tok {
        None => env.set(name, CdfValue::DefinedUnit),
        Some(w) if w.eq_ignore_ascii_case("OVERRIDE") => env.set(name, CdfValue::DefinedUnit),
        Some(w) => bind_literal_token_to_env(name, w, env),
    }
}

/// Whether `OVERRIDE` was specified on a `>>DEFINE` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefineOverrideMode {
    /// Keep existing binding when already defined (`>>DEFINE X ...`).
    PreserveExisting,
    /// Replace existing binding (`>>DEFINE X ... OVERRIDE`).
    OverrideExisting,
}

/// Resolves `>>DEFINE <name> [AS] PARAMETER [OVERRIDE]` from CLI `-D` or process environment.
///
/// # Arguments
///
/// * `name` - Target compilation variable identifier.
/// * `override_mode` - Whether `OVERRIDE` was specified.
/// * `env` - Mutable [`CdfEnv`].
fn apply_define_parameter(name: &str, override_mode: DefineOverrideMode, env: &mut CdfEnv) {
    let up = name.to_ascii_uppercase();
    if env.get(name).is_some()
        && override_mode == DefineOverrideMode::PreserveExisting
        && !env.external_params.contains_key(&up)
    {
        return;
    }
    let resolved = env.external_params.get(&up).cloned().or_else(|| {
        std::env::var(&up)
            .ok()
            .or_else(|| std::env::var(name).ok())
            .map(|v| parse_external_param_str(&v))
    });
    match resolved {
        Some(val) => env.set(name, val),
        None => env.set(name, CdfValue::Unset),
    }
}

/// Binds a literal token (`"text"`, `'text'`, or integer) to `name` in `env`.
///
/// # Arguments
///
/// * `name` - Variable identifier.
/// * `raw_tok` - Quote-preserved literal token.
/// * `env` - Mutable [`CdfEnv`].
fn bind_literal_token_to_env(name: &str, raw_tok: &str, env: &mut CdfEnv) {
    let up = name.to_ascii_uppercase();
    env.raw_tokens.insert(up.clone(), String::from(raw_tok));
    let val = raw_tok.parse::<i128>().map_or_else(
        |_| {
            raw_tok
                .strip_prefix(DQ)
                .and_then(|s| s.strip_suffix(DQ))
                .map(|inner| inner.replace(r#""""#, r#"""#))
                .or_else(|| {
                    raw_tok
                        .strip_prefix(SQ)
                        .and_then(|s| s.strip_suffix(SQ))
                        .map(|inner| inner.replace("''", "'"))
                })
                .map_or_else(|| CdfValue::Text(String::from(raw_tok)), CdfValue::Text)
        },
        CdfValue::Integer,
    );
    env.vars.insert(up, val);
}

/// Expands `>>DEFINE` / `$SET CONSTANT` variables across whole identifier tokens outside literals/comments.
///
/// # Arguments
///
/// * `code` - Active source line code slice.
/// * `raw_tokens` - Uppercase variable name -> raw replacement text map.
#[must_use]
fn substitute_cdf_vars(code: &str, raw_tokens: &BTreeMap<String, String>) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0_usize;
    while let Some(&b) = bytes.get(i) {
        if b == b'*' && bytes.get(i + 1) == Some(&b'>') {
            out.push_str(code.get(i..).unwrap_or(""));
            break;
        }
        if b == 0x22 || b == 0x27 {
            let quote = b;
            let start = i;
            i += 1;
            while let Some(&cb) = bytes.get(i) {
                i += 1;
                if cb == quote {
                    if bytes.get(i) == Some(&quote) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            out.push_str(code.get(start..i).unwrap_or(""));
            continue;
        }
        if is_cdf_ident_char(b) && !b.is_ascii_digit() {
            let start = i;
            i += 1;
            while let Some(&cb) = bytes.get(i) {
                if is_cdf_ident_char(cb) {
                    i += 1;
                } else {
                    break;
                }
            }
            let word = code.get(start..i).unwrap_or("");
            if let Some(rep) = raw_tokens.get(&word.to_ascii_uppercase()) {
                out.push_str(rep);
            } else {
                out.push_str(word);
            }
            continue;
        }
        let ch = code.get(i..).and_then(|s| s.chars().next()).unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

/// Returns `true` if `b` may appear inside a COBOL / CDF identifier (`A-Z`, `a-z`, `0-9`, `-`, `_`).
///
/// # Arguments
///
/// * `b` - Candidate ASCII byte.
#[must_use]
const fn is_cdf_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// Parses `>>TURN ec-name ... CHECKING {ON [[WITH] LOCATION] | OFF}`.
///
/// # Arguments
///
/// * `rest` - Tokens following `>>TURN`.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Mutable [`CdfEnv`].
/// * `sink` - Diagnostic sink.
fn handle_turn(rest: &str, span: SourceSpan, env: &mut CdfEnv, sink: &mut DiagnosticSink) {
    let words: Vec<&str> = rest
        .split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';')
        .filter(|s| !s.is_empty())
        .collect();
    let Some(chk_pos) = words
        .iter()
        .position(|w| w.eq_ignore_ascii_case("CHECKING"))
    else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("expected `CHECKING` in `>>TURN` directive"),
        ));
        return;
    };
    let ec_names: Vec<String> = words
        .get(..chk_pos)
        .unwrap_or(&[])
        .iter()
        .map(|w| w.to_ascii_uppercase())
        .collect();
    let tail = words.get(chk_pos + 1..).unwrap_or(&[]);
    let state = if tail.first().is_some_and(|w| w.eq_ignore_ascii_case("OFF")) {
        TurnCheckingState::Disabled
    } else if tail.iter().any(|w| w.eq_ignore_ascii_case("LOCATION")) {
        TurnCheckingState::EnabledWithLocation
    } else {
        TurnCheckingState::Enabled
    };
    env.turn_records.push(TurnDirectiveRecord {
        exception_names: ec_names,
        state,
        span,
    });
}

/// Evaluates a CDF boolean condition (`OR`, `AND`, `NOT`, `DEFINED(...)`, `[IS] [NOT] DEFINED`, comparisons).
///
/// # Arguments
///
/// * `expr` - Raw boolean expression string.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Active [`CdfEnv`].
/// * `sink` - Diagnostic sink.
#[must_use]
fn eval_cdf_bool_expr(
    expr: &str,
    span: SourceSpan,
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(span),
            String::from("empty conditional expression in CDF directive"),
        ));
        return false;
    }

    if let Some((lhs, rhs)) = split_top_kw(trimmed, " OR ") {
        return eval_cdf_bool_expr(lhs, span, env, sink)
            || eval_cdf_bool_expr(rhs, span, env, sink);
    }
    if let Some((lhs, rhs)) = split_top_kw(trimmed, " AND ") {
        return eval_cdf_bool_expr(lhs, span, env, sink)
            && eval_cdf_bool_expr(rhs, span, env, sink);
    }

    let upper = trimmed.to_ascii_uppercase();
    if let Some(inner) = upper.strip_prefix("NOT ") {
        let orig_inner = trimmed.get(4..).unwrap_or(inner);
        return !eval_cdf_bool_expr(orig_inner, span, env, sink);
    }
    if let Some(def_arg) = upper
        .strip_prefix("DEFINED(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return env.get(def_arg.trim()).is_some();
    }
    if let Some(var) = upper
        .strip_suffix(" IS NOT DEFINED")
        .or_else(|| upper.strip_suffix(" NOT DEFINED"))
        .or_else(|| upper.strip_suffix(" IS NOT SET"))
        .or_else(|| upper.strip_suffix(" NOT SET"))
    {
        return env.get(var.trim()).is_none();
    }
    if let Some(var) = upper
        .strip_suffix(" IS DEFINED")
        .or_else(|| upper.strip_suffix(" DEFINED"))
        .or_else(|| upper.strip_suffix(" IS SET"))
        .or_else(|| upper.strip_suffix(" SET"))
    {
        return env.get(var.trim()).is_some();
    }
    if let Some(var) = upper.strip_prefix("DEFINED ") {
        return env.get(var.trim()).is_some();
    }

    eval_cdf_comparison(trimmed, span, env, sink)
}

/// Splits `s` on case-insensitive `kw_upper` outside quotes.
///
/// # Arguments
///
/// * `s` - Input expression.
/// * `kw_upper` - Uppercase keyword with surrounding spaces (`" OR "` / `" AND "`).
#[must_use]
fn split_top_kw<'a>(s: &'a str, kw_upper: &str) -> Option<(&'a str, &'a str)> {
    let mut in_quote: Option<char> = None;
    let kw_len = kw_upper.len();
    for (idx, ch) in s.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
        } else if ch == DQ || ch == SQ {
            in_quote = Some(ch);
        } else if s
            .get(idx..idx + kw_len)
            .is_some_and(|sub| sub.eq_ignore_ascii_case(kw_upper))
        {
            let lhs = s.get(..idx).unwrap_or("");
            let rhs = s.get(idx + kw_len..).unwrap_or("");
            return Some((lhs, rhs));
        }
    }
    None
}

/// Splits `expr` on the first relational symbol (`<>`, `!=`, `<=`, `>=`, `=`, `<`, `>`) outside quotes.
///
/// # Arguments
///
/// * `expr` - Candidate comparison expression.
#[must_use]
fn split_relational_expr(expr: &str) -> Option<(&str, RelKind, &str)> {
    let mut in_quote: Option<char> = None;
    let bytes = expr.as_bytes();
    for (idx, ch) in expr.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        if ch == DQ || ch == SQ {
            in_quote = Some(ch);
            continue;
        }
        let next = bytes.get(idx + 1).copied();
        let matched = match (ch, next) {
            ('<', Some(b'>')) | ('!', Some(b'=')) => Some((2, RelKind::Ne)),
            ('<', Some(b'=')) => Some((2, RelKind::Le)),
            ('>', Some(b'=')) => Some((2, RelKind::Ge)),
            ('=', _) => Some((1, RelKind::Eq)),
            ('<', _) => Some((1, RelKind::Lt)),
            ('>', _) => Some((1, RelKind::Gt)),
            _ => None,
        };
        if let Some((op_len, kind)) = matched {
            return Some((
                expr.get(..idx).unwrap_or(""),
                kind,
                expr.get(idx + op_len..).unwrap_or(""),
            ));
        }
    }
    None
}

/// Evaluates relational comparisons (`<>`, `!=`, `<=`, `>=`, `=`, `<`, `>`, word operators) or truthy atoms.
///
/// # Arguments
///
/// * `expr` - Atomic comparison string.
/// * `span` - Directive [`SourceSpan`].
/// * `env` - Active [`CdfEnv`].
/// * `sink` - [`DiagnosticSink`].
#[must_use]
fn eval_cdf_comparison(
    expr: &str,
    span: SourceSpan,
    env: &CdfEnv,
    sink: &mut DiagnosticSink,
) -> bool {
    if let Some((l_raw, pred, r_raw)) =
        split_relational_expr(expr).or_else(|| split_word_relational_expr(expr))
    {
        let lv = resolve_atom_text_or_int(l_raw.trim(), env);
        let rv = resolve_atom_text_or_int(r_raw.trim(), env);
        return compare_atoms(&lv, &rv, pred);
    }

    let t = expr.trim();
    if t.eq_ignore_ascii_case("TRUE") {
        return true;
    }
    if t.eq_ignore_ascii_case("FALSE") {
        return false;
    }
    if t.parse::<i128>().is_ok()
        || t.contains(" + ")
        || t.contains(" - ")
        || t.contains(" * ")
        || t.contains(" / ")
    {
        return eval_cdf_int_atom(t, env) != 0;
    }
    if let Some(val) = env.vars.get(&t.to_ascii_uppercase()) {
        return match val {
            CdfValue::Integer(n) => *n != 0,
            CdfValue::DefinedUnit | CdfValue::Text(_) => true,
            CdfValue::Unset => false,
        };
    }

    sink.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(span),
        String::from("invalid IF directive"),
    ));
    false
}

/// Splits COBOL word relational operators (`IS NOT EQUAL TO`, `IS GREATER THAN`, etc.) in CDF `>>IF`.
///
/// # Arguments
///
/// * `expr` - Candidate CDF comparison string.
#[must_use]
fn split_word_relational_expr(expr: &str) -> Option<(&str, RelKind, &str)> {
    for (pat, kind) in [
        (" IS NOT GREATER THAN OR EQUAL TO ", RelKind::Lt),
        (" NOT GREATER THAN OR EQUAL TO ", RelKind::Lt),
        (" IS NOT LESS THAN OR EQUAL TO ", RelKind::Gt),
        (" NOT LESS THAN OR EQUAL TO ", RelKind::Gt),
        (" IS GREATER THAN OR EQUAL TO ", RelKind::Ge),
        (" GREATER THAN OR EQUAL TO ", RelKind::Ge),
        (" IS LESS THAN OR EQUAL TO ", RelKind::Le),
        (" LESS THAN OR EQUAL TO ", RelKind::Le),
        (" IS NOT GREATER THAN ", RelKind::Le),
        (" NOT GREATER THAN ", RelKind::Le),
        (" IS NOT LESS THAN ", RelKind::Ge),
        (" NOT LESS THAN ", RelKind::Ge),
        (" IS NOT EQUAL TO ", RelKind::Ne),
        (" NOT EQUAL TO ", RelKind::Ne),
        (" IS NOT EQUAL ", RelKind::Ne),
        (" NOT EQUAL ", RelKind::Ne),
        (" IS GREATER THAN ", RelKind::Gt),
        (" GREATER THAN ", RelKind::Gt),
        (" IS LESS THAN ", RelKind::Lt),
        (" LESS THAN ", RelKind::Lt),
        (" IS EQUAL TO ", RelKind::Eq),
        (" EQUAL TO ", RelKind::Eq),
        (" IS EQUALS ", RelKind::Eq),
        (" EQUALS ", RelKind::Eq),
        (" IS EQUAL ", RelKind::Eq),
        (" EQUAL ", RelKind::Eq),
    ] {
        if let Some((lhs, rhs)) = split_top_kw(expr, pat) {
            return Some((lhs, kind, rhs));
        }
    }
    None
}

/// Relational operator tag for CDF comparisons.
#[derive(Debug, Clone, Copy)]
enum RelKind {
    /// `=`
    Eq,
    /// `<>` / `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Evaluates an arithmetic CDF expression (`+`, `-`, `*`, `/`) or variable/integer atom.
///
/// # Arguments
///
/// * `raw` - Expression text.
/// * `env` - Active [`CdfEnv`].
#[must_use]
fn eval_cdf_int_atom(raw: &str, env: &CdfEnv) -> i128 {
    let t = raw.trim();
    if let Some((a, b)) = t.rsplit_once(" + ") {
        return eval_cdf_int_atom(a, env).saturating_add(eval_cdf_int_atom(b, env));
    }
    if let Some((a, b)) = t.rsplit_once(" - ") {
        return eval_cdf_int_atom(a, env).saturating_sub(eval_cdf_int_atom(b, env));
    }
    if let Some((a, b)) = t.rsplit_once(" * ") {
        return eval_cdf_int_atom(a, env).saturating_mul(eval_cdf_int_atom(b, env));
    }
    if let Some((a, b)) = t.rsplit_once(" / ") {
        let denom = eval_cdf_int_atom(b, env);
        return if denom == 0 {
            0
        } else {
            eval_cdf_int_atom(a, env) / denom
        };
    }
    if t.eq_ignore_ascii_case("TRUE") {
        return 1;
    }
    if t.eq_ignore_ascii_case("FALSE") {
        return 0;
    }
    if let Ok(n) = t.parse::<i128>() {
        return n;
    }
    match env.vars.get(&t.to_ascii_uppercase()) {
        Some(CdfValue::Integer(n)) => *n,
        Some(CdfValue::DefinedUnit | CdfValue::Text(_)) => 1,
        Some(CdfValue::Unset) | None => 0,
    }
}

/// Resolved scalar operand for CDF relational comparisons.
enum ResolvedAtom {
    /// Signed integer value.
    Int(i128),
    /// String value.
    Str(String),
}

/// Resolves an operand into either [`ResolvedAtom::Int`] or [`ResolvedAtom::Str`].
///
/// # Arguments
///
/// * `raw` - Operand text.
/// * `env` - Active [`CdfEnv`].
#[must_use]
fn resolve_atom_text_or_int(raw: &str, env: &CdfEnv) -> ResolvedAtom {
    if let Some(lit) = raw.strip_prefix(DQ).and_then(|s| s.strip_suffix(DQ)) {
        return ResolvedAtom::Str(lit.replace(r#""""#, r#"""#));
    }
    if let Some(lit) = raw.strip_prefix(SQ).and_then(|s| s.strip_suffix(SQ)) {
        return ResolvedAtom::Str(lit.replace("''", "'"));
    }
    if let Some(CdfValue::Text(s)) = env.get(raw) {
        return ResolvedAtom::Str(s.clone());
    }
    ResolvedAtom::Int(eval_cdf_int_atom(raw, env))
}

/// Applies `pred` between two [`ResolvedAtom`] operands.
///
/// # Arguments
///
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
/// * `pred` - Relational predicate.
#[must_use]
fn compare_atoms(lhs: &ResolvedAtom, rhs: &ResolvedAtom, pred: RelKind) -> bool {
    if let (ResolvedAtom::Str(a), ResolvedAtom::Str(b)) = (lhs, rhs) {
        return match pred {
            RelKind::Eq => a == b,
            RelKind::Ne => a != b,
            RelKind::Lt => a < b,
            RelKind::Le => a <= b,
            RelKind::Gt => a > b,
            RelKind::Ge => a >= b,
        };
    }
    let a = match lhs {
        ResolvedAtom::Int(n) => *n,
        ResolvedAtom::Str(_) => 0,
    };
    let b = match rhs {
        ResolvedAtom::Int(n) => *n,
        ResolvedAtom::Str(_) => 0,
    };
    match pred {
        RelKind::Eq => a == b,
        RelKind::Ne => a != b,
        RelKind::Lt => a < b,
        RelKind::Le => a <= b,
        RelKind::Gt => a > b,
        RelKind::Ge => a >= b,
    }
}
