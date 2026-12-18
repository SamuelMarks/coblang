//! Compiler warning groups and `-W*` / `-Werror` CLI flag state machine.

use std::collections::BTreeMap;

use coblang_common::{CoblangError, DiagnosticSeverity, Result};

/// Strongly-typed compiler warning group controlled by `-W<name>` / `-Wno-<name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WarningGroup {
    /// Archaic COBOL language elements (`-Warchaic`).
    Archaic,
    /// Obsolete COBOL language elements (`-Wobsolete`).
    Obsolete,
    /// Incompatible or larger `REDEFINES` declarations (`-Wredefinition`).
    Redefinition,
    /// Definite overlapping `MOVE` source/destination slices (`-Woverlap`).
    Overlap,
    /// Potential dynamic overlapping `MOVE` slices (`-Wpossible-overlap`).
    PossibleOverlap,
    /// Potential literal or field truncation (`-Wtruncate`).
    Truncate,
    /// Potential move digit truncation between variables (`-Wpossible-truncate`).
    PossibleTruncate,
    /// Standard category/type checking warnings (`-Wtyping`).
    Typing,
    /// Strict category/type checking warnings (`-Wstrict-typing`).
    StrictTyping,
    /// Constant relational/conditional expressions (`-Wconstant-expression`).
    ConstantExpression,
    /// Constant numeric-literal relational expressions (`-Wconstant-numlit-expression`).
    ConstantNumlitExpression,
    /// Implicitly defined variables or special registers (`-Wimplicit-define`).
    ImplicitDefine,
    /// Ambiguous operator/condition parenthesization (`-Wparentheses`).
    Parentheses,
    /// Missing explicit `END-*` scope terminators (`-Wterminator`).
    Terminator,
    /// Non-numeric or out-of-order cols 1–6 sequence numbers (`-Wsequence`).
    Sequence,
    /// Non-blank text truncated past column 72 in fixed form (`-Wcolumn-overflow`).
    ColumnOverflow,
    /// Mismatched `CALL` argument count or size (`-Wcall-params`).
    CallParams,
    /// Non-standard vendor dialect extensions (`-Wdialect`).
    DialectExtension,
    /// Additional semantic lints such as constant `PERFORM UNTIL` (`-Wadditional`).
    Additional,
    /// Unfinished or pending implementation features (`-Wunfinished` / `-Wpending`).
    Unfinished,
    /// Unreachable statements following `GO TO` / `STOP RUN` (`-Wunreachable`).
    Unreachable,
    /// Declared but unreferenced data items or paragraphs (`-Wunused`).
    Unused,
    /// Optional/missing separator periods (`-Wmissing-period`).
    MissingPeriod,
    /// Empty imperative statement bodies such as `WHEN` without statement (`-Wmissing-statement`).
    MissingStatement,
    /// Errors downgraded to warnings inside statically unreachable branches (`-Wignored-error`).
    IgnoredError,
    /// General `GnuCOBOL` warnings (`-Wothers`).
    Others,
    /// Unrecognized IBM `PROCESS` / `CBL` / `@OPTIONS` compiler cards (`-Wibm-cdf`).
    IbmCdf,
    /// Direct `GO TO SECTION` transfers (`-Wgoto-section`).
    GotoSection,
    /// Cross-section `GO TO` paragraph transfers (`-Wgoto-different-section`).
    GotoDifferentSection,
    /// Suspicious or inverted `PERFORM ... THRU` ranges (`-Wsuspicious-perform-thru`).
    SuspiciousPerformThru,
}

impl WarningGroup {
    /// Ordered slice of all warning groups.
    pub const ALL: &'static [Self] = &[
        Self::Archaic,
        Self::Obsolete,
        Self::Redefinition,
        Self::Overlap,
        Self::PossibleOverlap,
        Self::Truncate,
        Self::PossibleTruncate,
        Self::Typing,
        Self::StrictTyping,
        Self::ConstantExpression,
        Self::ConstantNumlitExpression,
        Self::ImplicitDefine,
        Self::Parentheses,
        Self::Terminator,
        Self::Sequence,
        Self::ColumnOverflow,
        Self::CallParams,
        Self::DialectExtension,
        Self::Additional,
        Self::Unfinished,
        Self::Unreachable,
        Self::Unused,
        Self::MissingPeriod,
        Self::MissingStatement,
        Self::IgnoredError,
        Self::Others,
        Self::IbmCdf,
        Self::GotoSection,
        Self::GotoDifferentSection,
        Self::SuspiciousPerformThru,
    ];

    /// Subset of groups enabled by `-Wall`.
    pub const WALL_GROUPS: &'static [Self] = &[
        Self::Archaic,
        Self::Obsolete,
        Self::Redefinition,
        Self::Overlap,
        Self::PossibleOverlap,
        Self::Truncate,
        Self::Typing,
        Self::ConstantExpression,
        Self::ConstantNumlitExpression,
        Self::ImplicitDefine,
        Self::Parentheses,
        Self::ColumnOverflow,
        Self::CallParams,
        Self::Additional,
        Self::Unfinished,
        Self::MissingPeriod,
        Self::MissingStatement,
        Self::IgnoredError,
        Self::Others,
        Self::IbmCdf,
        Self::GotoSection,
        Self::GotoDifferentSection,
        Self::SuspiciousPerformThru,
    ];

    /// Canonical CLI flag stem (following `-W` or `-Wno-`).
    #[must_use]
    pub const fn flag_name(self) -> &'static str {
        match self {
            Self::Archaic => "archaic",
            Self::Obsolete => "obsolete",
            Self::Redefinition => "redefinition",
            Self::Overlap => "overlap",
            Self::PossibleOverlap => "possible-overlap",
            Self::Truncate => "truncate",
            Self::PossibleTruncate => "possible-truncate",
            Self::Typing => "typing",
            Self::StrictTyping => "strict-typing",
            Self::ConstantExpression => "constant-expression",
            Self::ConstantNumlitExpression => "constant-numlit-expression",
            Self::ImplicitDefine => "implicit-define",
            Self::Parentheses => "parentheses",
            Self::Terminator => "terminator",
            Self::Sequence => "sequence",
            Self::ColumnOverflow => "column-overflow",
            Self::CallParams => "call-params",
            Self::DialectExtension => "dialect",
            Self::Additional => "additional",
            Self::Unfinished => "unfinished",
            Self::Unreachable => "unreachable",
            Self::Unused => "unused",
            Self::MissingPeriod => "missing-period",
            Self::MissingStatement => "missing-statement",
            Self::IgnoredError => "ignored-error",
            Self::Others => "others",
            Self::IbmCdf => "ibm-cdf",
            Self::GotoSection => "goto-section",
            Self::GotoDifferentSection => "goto-different-section",
            Self::SuspiciousPerformThru => "suspicious-perform-thru",
        }
    }

    /// Parses a [`WarningGroup`] from its CLI stem.
    ///
    /// # Arguments
    ///
    /// * `name` - Flag stem following `-W`, `-Wno-`, `-Werror=`, or `-Wno-error=`.
    #[must_use]
    pub fn from_flag_name(name: &str) -> Option<Self> {
        match name {
            "archaic" | "segment" => Some(Self::Archaic),
            "obsolete" => Some(Self::Obsolete),
            "redefinition" => Some(Self::Redefinition),
            "overlap" => Some(Self::Overlap),
            "possible-overlap" => Some(Self::PossibleOverlap),
            "truncate" | "truncation" => Some(Self::Truncate),
            "possible-truncate" => Some(Self::PossibleTruncate),
            "typing" => Some(Self::Typing),
            "strict-typing" => Some(Self::StrictTyping),
            "constant-expression" => Some(Self::ConstantExpression),
            "constant-numlit-expression" => Some(Self::ConstantNumlitExpression),
            "implicit-define" | "linkage" => Some(Self::ImplicitDefine),
            "parentheses" => Some(Self::Parentheses),
            "terminator" => Some(Self::Terminator),
            "sequence" | "missing-newline" => Some(Self::Sequence),
            "column-overflow" => Some(Self::ColumnOverflow),
            "call-params" => Some(Self::CallParams),
            "missing-period" => Some(Self::MissingPeriod),
            "missing-statement" => Some(Self::MissingStatement),
            "ignored-error" => Some(Self::IgnoredError),
            "others" => Some(Self::Others),
            "ibm-cdf" => Some(Self::IbmCdf),
            "goto-different-section" => Some(Self::GotoDifferentSection),
            "suspicious-perform-thru" => Some(Self::SuspiciousPerformThru),
            "additional" => Some(Self::Additional),
            "dialect" | "any-length" | "recording-mode" | "unsupported" | "larger-01-redefines" => {
                Some(Self::DialectExtension)
            }
            "unfinished" | "pending" => Some(Self::Unfinished),
            "unreachable" => Some(Self::Unreachable),
            "goto-section" => Some(Self::GotoSection),
            "unused" => Some(Self::Unused),
            _ => None,
        }
    }
}

/// Whether a [`WarningGroup`] is currently enabled or suppressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupEnableState {
    /// Suppressed (`-Wno-<group>` or disabled by default).
    Suppressed,
    /// Emitted as a warning by default, but not promoted to error by bare `-Werror` unless explicitly enabled.
    DefaultSoft,
    /// Enabled (`-W<group>`, `-Wall`, `-Wextra`, or `-Werror=<group>`).
    Enabled,
}

/// Per-group `-Werror=<group>` / `-Wno-error=<group>` promotion override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupErrorOverride {
    /// Follows global `-Werror` / `-Wno-error`.
    FollowGlobal,
    /// Explicitly promoted to error (`-Werror=<group>`), surviving `-Wno-error`.
    ForceError,
    /// Explicitly kept as warning (`-Wno-error=<group>`), surviving `-Werror`.
    NeverError,
}

/// Orthogonal enablement and error-promotion state for a single [`WarningGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GroupDisposition {
    /// Whether warnings in this group are emitted at all.
    enabled: GroupEnableState,
    /// Group-specific `-Werror=` / `-Wno-error=` override.
    error_override: GroupErrorOverride,
}

/// Stateful warning configuration updated left-to-right by CLI flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarningPolicy {
    /// Global `-w` inhibit-all-warnings state.
    inhibit_all: GroupStateToggle,
    /// Global `-Werror` promote-all-warnings state.
    global_werror: GroupStateToggle,
    /// Per-group enabled/promoted disposition map.
    levels: BTreeMap<WarningGroup, GroupDisposition>,
}

/// Explicit two-state toggle avoiding raw boolean fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupStateToggle {
    /// Inactive.
    Inactive,
    /// Active.
    Active,
}

impl Default for WarningPolicy {
    /// Creates the default [`WarningPolicy`] (core safety warnings enabled, `-Werror` off).
    fn default() -> Self {
        Self::new()
    }
}

impl WarningPolicy {
    /// Creates the default [`WarningPolicy`].
    #[must_use]
    pub fn new() -> Self {
        let mut levels = BTreeMap::new();
        for &grp in WarningGroup::ALL {
            let enabled = match grp {
                WarningGroup::Obsolete
                | WarningGroup::Redefinition
                | WarningGroup::Overlap
                | WarningGroup::Typing
                | WarningGroup::ConstantExpression
                | WarningGroup::Parentheses
                | WarningGroup::ColumnOverflow
                | WarningGroup::CallParams
                | WarningGroup::Unfinished
                | WarningGroup::MissingPeriod
                | WarningGroup::MissingStatement
                | WarningGroup::IgnoredError
                | WarningGroup::Others
                | WarningGroup::IbmCdf
                | WarningGroup::GotoSection
                | WarningGroup::SuspiciousPerformThru => GroupEnableState::Enabled,
                WarningGroup::ConstantNumlitExpression => GroupEnableState::DefaultSoft,
                WarningGroup::Archaic
                | WarningGroup::PossibleOverlap
                | WarningGroup::Truncate
                | WarningGroup::PossibleTruncate
                | WarningGroup::StrictTyping
                | WarningGroup::ImplicitDefine
                | WarningGroup::Terminator
                | WarningGroup::Sequence
                | WarningGroup::DialectExtension
                | WarningGroup::Additional
                | WarningGroup::GotoDifferentSection
                | WarningGroup::Unreachable
                | WarningGroup::Unused => GroupEnableState::Suppressed,
            };
            levels.insert(
                grp,
                GroupDisposition {
                    enabled,
                    error_override: GroupErrorOverride::FollowGlobal,
                },
            );
        }
        Self {
            inhibit_all: GroupStateToggle::Inactive,
            global_werror: GroupStateToggle::Inactive,
            levels,
        }
    }

    /// Applies a single warning CLI flag (`-w`, `-Wall`, `-Wextra`, `-W*`, `-Wno-*`, `-Werror*`).
    ///
    /// # Arguments
    ///
    /// * `flag` - Raw CLI option token starting with `-w` or `-W`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `flag` names an unrecognized warning group.
    pub fn apply_cli_flag(&mut self, flag: &str) -> Result<()> {
        match flag {
            "-w" | "-Wno-all" => {
                self.inhibit_all = GroupStateToggle::Active;
                Ok(())
            }
            "-Wall" => {
                self.inhibit_all = GroupStateToggle::Inactive;
                for &grp in WarningGroup::WALL_GROUPS {
                    self.enable_group(grp);
                }
                Ok(())
            }
            "-Wextra" | "-W" => {
                self.inhibit_all = GroupStateToggle::Inactive;
                for &grp in WarningGroup::ALL {
                    self.enable_group(grp);
                }
                Ok(())
            }
            "-Werror" => {
                self.global_werror = GroupStateToggle::Active;
                Ok(())
            }
            "-Wfatal-errors" | "-Wno-fatal-errors" => Ok(()),
            "-Wno-error" => {
                self.global_werror = GroupStateToggle::Inactive;
                Ok(())
            }
            _ => self.apply_named_group_flag(flag),
        }
    }

    /// Parses and applies `-Werror=<grp>`, `-Wno-error=<grp>`, `-Wno-<grp>`, or `-W<grp>`.
    ///
    /// # Arguments
    ///
    /// * `flag` - Raw CLI flag string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `flag` is not a recognized warning option.
    fn apply_named_group_flag(&mut self, flag: &str) -> Result<()> {
        if flag.starts_with("-Wfatal-errors=") {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid `-Wfatal-errors=` argument `{flag}`"),
            });
        }
        if let Some(name) = flag.strip_prefix("-Werror=") {
            let grp = parse_group_or_err(name, flag)?;
            self.inhibit_all = GroupStateToggle::Inactive;
            self.promote_group(grp);
            return Ok(());
        }
        if let Some(name) = flag.strip_prefix("-Wno-error=") {
            let grp = parse_group_or_err(name, flag)?;
            self.unpromote_group(grp);
            return Ok(());
        }
        if let Some(name) = flag.strip_prefix("-Wno-") {
            let grp = parse_group_or_err(name, flag)?;
            self.suppress_group(grp);
            if grp == WarningGroup::Typing {
                self.suppress_group(WarningGroup::StrictTyping);
            } else if grp == WarningGroup::ConstantExpression {
                self.suppress_group(WarningGroup::ConstantNumlitExpression);
            }
            return Ok(());
        }
        if let Some(name) = flag.strip_prefix("-W") {
            let grp = parse_group_or_err(name, flag)?;
            self.inhibit_all = GroupStateToggle::Inactive;
            self.enable_group(grp);
            if grp == WarningGroup::ConstantExpression {
                self.enable_group(WarningGroup::ConstantNumlitExpression);
            }
            return Ok(());
        }
        Err(CoblangError::InvalidCli {
            message: format!("unrecognized warning flag `{flag}`"),
        })
    }

    /// Marks `group` as enabled while preserving its `GroupErrorOverride`.
    ///
    /// # Arguments
    ///
    /// * `group` - Warning group to enable.
    fn enable_group(&mut self, group: WarningGroup) {
        self.levels
            .entry(group)
            .and_modify(|d| d.enabled = GroupEnableState::Enabled);
    }

    /// Marks `group` as suppressed while preserving its `GroupErrorOverride`.
    ///
    /// # Arguments
    ///
    /// * `group` - Warning group to suppress.
    fn suppress_group(&mut self, group: WarningGroup) {
        self.levels
            .entry(group)
            .and_modify(|d| d.enabled = GroupEnableState::Suppressed);
    }

    /// Enables `group` and forces promotion to error (`-Werror=<group>`).
    ///
    /// # Arguments
    ///
    /// * `group` - Warning group to promote.
    fn promote_group(&mut self, group: WarningGroup) {
        self.levels.insert(
            group,
            GroupDisposition {
                enabled: GroupEnableState::Enabled,
                error_override: GroupErrorOverride::ForceError,
            },
        );
    }

    /// Prevents `group` from being promoted to error (`-Wno-error=<group>`) without enabling it.
    ///
    /// # Arguments
    ///
    /// * `group` - Warning group to mark `NeverError`.
    fn unpromote_group(&mut self, group: WarningGroup) {
        self.levels
            .entry(group)
            .and_modify(|d| d.error_override = GroupErrorOverride::NeverError);
    }

    /// Resolves the effective [`DiagnosticSeverity`] for a warning belonging to `group`.
    ///
    /// Returns `None` when the warning is suppressed by `-w` or `-Wno-<group>`.
    ///
    /// # Arguments
    ///
    /// * `group` - Warning group to classify.
    #[must_use]
    pub fn classify(&self, group: WarningGroup) -> Option<DiagnosticSeverity> {
        if self.inhibit_all == GroupStateToggle::Active {
            return None;
        }
        let disp = self
            .levels
            .get(&group)
            .copied()
            .unwrap_or(GroupDisposition {
                enabled: GroupEnableState::Suppressed,
                error_override: GroupErrorOverride::FollowGlobal,
            });
        match disp.enabled {
            GroupEnableState::Suppressed => None,
            GroupEnableState::DefaultSoft => Some(DiagnosticSeverity::Warning),
            GroupEnableState::Enabled => match disp.error_override {
                GroupErrorOverride::ForceError => Some(DiagnosticSeverity::Error),
                GroupErrorOverride::NeverError => Some(DiagnosticSeverity::Warning),
                GroupErrorOverride::FollowGlobal => {
                    if self.global_werror == GroupStateToggle::Active {
                        Some(DiagnosticSeverity::Error)
                    } else {
                        Some(DiagnosticSeverity::Warning)
                    }
                }
            },
        }
    }
}

/// Resolves `name` to a [`WarningGroup`] or constructs [`CoblangError::InvalidCli`].
///
/// # Arguments
///
/// * `name` - Group stem string.
/// * `full_flag` - Full CLI token for error reporting.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `name` is unknown.
fn parse_group_or_err(name: &str, full_flag: &str) -> Result<WarningGroup> {
    WarningGroup::from_flag_name(name).ok_or_else(|| CoblangError::InvalidCli {
        message: format!("unknown warning option `{full_flag}`"),
    })
}

#[cfg(test)]
/// Unit tests for [`WarningPolicy`] CLI flag state transitions and `goto-section` coupled aliases.
mod tests {
    use super::*;

    /// Exercises `Default`, `-Wfatal-errors=*`, `goto-section` alias coupling, and `unpromote_group` branches.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn extended_warning_groups_and_goto_section_branches() {
        for &g in WarningGroup::ALL {
            assert_eq!(WarningGroup::from_flag_name(g.flag_name()), Some(g));
        }
        assert_eq!(WarningGroup::from_flag_name("unknown-grp"), None);

        let mut pol = WarningPolicy::default();
        for ok_flag in [
            "-w",
            "-Wno-all",
            "-Wall",
            "-Wextra",
            "-W",
            "-Werror",
            "-Wfatal-errors",
            "-Wno-fatal-errors",
            "-Werror=others",
            "-Wno-error",
            "-Werror=others",
            "-Wno-error=others",
            "-Wno-others",
            "-Wothers",
        ] {
            assert!(pol.apply_cli_flag(ok_flag).is_ok());
        }
        for bad_flag in [
            "-Wfatal-errors=",
            "-Wfatal-errors=5",
            "-Wfatal-errors=abc",
            "-Werror=bad",
            "-Wno-error=bad",
            "-Wno-bad",
            "-Wbad",
            "-X",
        ] {
            assert!(pol.apply_cli_flag(bad_flag).is_err());
        }

        assert!(pol.apply_cli_flag("-Werror=goto-section").is_ok());
        assert_eq!(
            pol.classify(WarningGroup::GotoSection),
            Some(DiagnosticSeverity::Error)
        );
        assert_eq!(
            pol.classify(WarningGroup::GotoDifferentSection),
            Some(DiagnosticSeverity::Warning)
        );
        // Enabling an already-promoted group preserves PromoteToError.
        assert!(pol.apply_cli_flag("-Wgoto-section").is_ok());
        assert_eq!(
            pol.classify(WarningGroup::GotoSection),
            Some(DiagnosticSeverity::Error)
        );

        assert!(pol.apply_cli_flag("-Wno-error=goto-section").is_ok());
        assert_eq!(
            pol.classify(WarningGroup::GotoSection),
            Some(DiagnosticSeverity::Warning)
        );
        // Demoting a non-promoted group is a no-op.
        assert!(pol.apply_cli_flag("-Wno-error=goto-section").is_ok());

        assert!(pol.apply_cli_flag("-Wno-goto-section").is_ok());
        assert_eq!(pol.classify(WarningGroup::GotoSection), None);

        assert!(pol.apply_cli_flag("-Wgoto-section").is_ok());
        assert_eq!(
            pol.classify(WarningGroup::GotoSection),
            Some(DiagnosticSeverity::Warning)
        );
    }
}
