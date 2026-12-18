//! Typed AST nodes for the ANSI Communications Module (`CD`).

use coblang_common::{SourceSpan, SymbolId};

use super::data_div::DataEntry;
use super::proc_div::{DataRef, Expr, Stmt};

/// Whether `FOR INITIAL INPUT` / `FOR INITIAL I-O` was specified on a `CD` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommInitialPresence {
    /// Standard non-`INITIAL` communication description.
    #[default]
    Standard,
    /// `INITIAL` communication description scheduled at program initiation.
    Initial,
}

impl CommInitialPresence {
    /// Returns `true` when `INITIAL` was specified on the `CD` header.
    #[must_use]
    pub const fn is_initial(self) -> bool {
        matches!(self, Self::Initial)
    }
}

/// Direction and table-multiplicity metadata of a `CD` entry in `COMMUNICATION SECTION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommDirectionAst {
    /// `CD cd-name [FOR] [INITIAL] INPUT` (`87`-byte descriptor).
    Input {
        /// Whether `INITIAL` was specified.
        initial: CommInitialPresence,
    },
    /// `CD cd-name [FOR] OUTPUT` (`10 + 13 * dest_occurs` bytes).
    Output {
        /// `DESTINATION TABLE OCCURS n TIMES` capacity (`1` when omitted).
        dest_occurs: u32,
    },
    /// `CD cd-name [FOR] [INITIAL] I-O` (`33`-byte descriptor).
    Io {
        /// Whether `INITIAL` was specified.
        initial: CommInitialPresence,
    },
}

/// Complete `CD` communication description entry in `COMMUNICATION SECTION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommDescriptionAst {
    /// Declared `CD` symbol name.
    pub cd_name: SymbolId,
    /// Direction (`INPUT`, `OUTPUT`, or `I-O`) and `INITIAL` / `OCCURS` metadata.
    pub direction: CommDirectionAst,
    /// Synthesized `01 <cd-name>` group and fixed-offset ANSI subfield entries.
    pub synthesized_cd_entries: Vec<DataEntry>,
    /// Explicit `01`..`88` record description entries overlaying `<cd-name>`.
    pub record_entries: Vec<DataEntry>,
    /// Source span of the `CD` header and clauses.
    pub span: SourceSpan,
}

/// Toggle verb selector for `ENABLE` vs `DISABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommToggleAction {
    /// `ENABLE` communication queue or terminal.
    Enable,
    /// `DISABLE` communication queue or terminal.
    Disable,
}

/// Endpoint direction and `TERMINAL` qualifier on `ENABLE` / `DISABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommEndpointMode {
    /// `INPUT cd-name` queue mode.
    InputQueue,
    /// `INPUT TERMINAL cd-name` single-source terminal mode.
    InputTerminal,
    /// `I-O TERMINAL cd-name` bidirectional terminal mode.
    IoTerminal,
    /// `OUTPUT cd-name` destination mode.
    OutputDestination,
}

/// Delivery granularity on `RECEIVE cd-name {MESSAGE | SEGMENT} INTO ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommReceiveUnit {
    /// `MESSAGE` (coalesces `ESI` segments up to `EMI` or `EGI`).
    Message,
    /// `SEGMENT` (delivers each `ESI`, `EMI`, or `EGI` segment individually).
    Segment,
}

/// Delimiter indicator on `SEND cd-name ... [WITH {ESI | EMI | EGI | identifier}]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommSendIndicatorAst {
    /// No `WITH` clause (partial segment indicator `'0'`).
    None,
    /// `WITH ESI` (`End of Segment Indicator`, `'1'`).
    Esi,
    /// `WITH EMI` (`End of Message Indicator`, `'2'`).
    Emi,
    /// `WITH EGI` (`End of Group Indicator`, `'3'`).
    Egi,
    /// `WITH identifier` evaluated dynamically (`0`..=`3`).
    Dynamic(Expr),
}

/// Vertical positioning side (`BEFORE` vs `AFTER`) on `SEND ... ADVANCING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommAdvancingSide {
    /// `BEFORE [ADVANCING]`.
    Before,
    /// `AFTER [ADVANCING]`.
    After,
}

/// Line count, `PAGE`, or mnemonic target on `SEND ... {BEFORE | AFTER} [ADVANCING] ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommAdvancingTargetAst {
    /// `PAGE` form-feed positioning.
    Page,
    /// Line-count expression (`expr [LINE | LINES]`).
    Lines(Expr),
}

/// Optional `{BEFORE | AFTER} [ADVANCING] ...` clause on `SEND`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommAdvancingAst {
    /// `BEFORE` vs `AFTER` positioning side.
    pub side: CommAdvancingSide,
    /// `PAGE` or line-count expression.
    pub target: CommAdvancingTargetAst,
}

/// Whether `REPLACING LINE` was specified on `SEND`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommReplaceLineMode {
    /// Normal transmission without `REPLACING LINE`.
    #[default]
    Normal,
    /// `REPLACING LINE` carriage-return overwrite mode.
    ReplacingLine,
}

/// Procedure Division statement belonging to the ANSI COBOL-68 / 74 / 85 Communications Module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommStmtAst {
    /// `ENABLE` or `DISABLE` `{INPUT [TERMINAL] | I-O TERMINAL | OUTPUT} cd-name [[WITH] KEY expr]`.
    EnableDisable {
        /// `ENABLE` vs `DISABLE`.
        action: CommToggleAction,
        /// Queue/terminal endpoint mode.
        mode: CommEndpointMode,
        /// Referenced `CD` descriptor.
        cd_ref: DataRef,
        /// Optional `[WITH] KEY expr` password expression.
        key: Option<Expr>,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `SEND cd-name [FROM expr] [WITH ...] [{BEFORE | AFTER} ...] [REPLACING LINE] [END-SEND]`.
    Send {
        /// Referenced `OUTPUT` or `I-O` `CD` descriptor.
        cd_ref: DataRef,
        /// Optional `FROM identifier` payload expression.
        from: Option<Expr>,
        /// Segment/message/group delimiter indicator.
        indicator: Box<CommSendIndicatorAst>,
        /// Optional `{BEFORE | AFTER} [ADVANCING]` clause.
        advancing: Option<Box<CommAdvancingAst>>,
        /// Optional `REPLACING LINE` mode.
        replacing_line: CommReplaceLineMode,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `RECEIVE cd-name {MESSAGE | SEGMENT} INTO id [NO DATA ...] [WITH DATA ...] [END-RECEIVE]`.
    Receive {
        /// Referenced `INPUT` or `I-O` `CD` descriptor.
        cd_ref: DataRef,
        /// `MESSAGE` vs `SEGMENT` granularity.
        unit: CommReceiveUnit,
        /// Target receiving area `INTO identifier`.
        into: DataRef,
        /// Imperative statements executed when queue has no available message/segment.
        no_data: Vec<Stmt>,
        /// Imperative statements executed when a message/segment is delivered.
        with_data: Vec<Stmt>,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `PURGE cd-name`.
    Purge {
        /// Referenced `CD` descriptor.
        cd_ref: DataRef,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `ACCEPT cd-name [MESSAGE] COUNT`.
    AcceptCount {
        /// Referenced `INPUT` `CD` descriptor.
        cd_ref: DataRef,
        /// Statement source span.
        span: SourceSpan,
    },
}

impl CommStmtAst {
    /// Returns the source span covering this Communications Module statement.
    #[must_use]
    pub const fn span(&self) -> SourceSpan {
        match self {
            Self::EnableDisable { span, .. }
            | Self::Send { span, .. }
            | Self::Receive { span, .. }
            | Self::Purge { span, .. }
            | Self::AcceptCount { span, .. } => *span,
        }
    }
}
