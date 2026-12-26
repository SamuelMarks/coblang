//! ISO COBOL Compiler Directing Facility (`>>DEFINE`, `>>IF`, `>>EVALUATE`, `>>TURN`, `CONTROL DIVISION`, `$SET`, `$XFD`).

/// Submodule `iso_directives` of `cdf`.
mod iso_directives;
/// Submodule `values_and_expr` of `cdf`.
mod values_and_expr;
/// Submodule `vendor_directives` of `cdf`.
mod vendor_directives;

use coblang_common::SourceSpan;
use coblang_diag::{DpcInDataMode, FeatureDisposition};
use std::collections::BTreeMap;

pub use self::values_and_expr::process_cdf_lines;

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

/// Whether `OVERRIDE` was specified on a `>>DEFINE` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefineOverrideMode {
    /// Keep existing binding when already defined (`>>DEFINE X ...`).
    PreserveExisting,
    /// Replace existing binding (`>>DEFINE X ... OVERRIDE`).
    OverrideExisting,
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

/// Resolved scalar operand for CDF relational comparisons.
enum ResolvedAtom {
    /// Signed integer value.
    Int(i128),
    /// String value.
    Str(String),
}
