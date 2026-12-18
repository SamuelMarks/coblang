//! High-Level IR nodes for the ANSI Communications Module (`CD`).

use coblang_common::{DataItemId, SourceSpan};

use crate::{HirExpr, HirPlace, HirStmt};

/// Direction of a resolved `COMMUNICATION SECTION` `CD` descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirCommDirection {
    /// `CD ... FOR [INITIAL] INPUT` (`87` bytes).
    Input,
    /// `CD ... FOR OUTPUT` (`10 + 13 * dest_occurs` bytes).
    Output,
    /// `CD ... FOR [INITIAL] I-O` (`33` bytes).
    Io,
}

impl HirCommDirection {
    /// Encodes this `CD` direction into its runtime C-ABI code (`0` = `Input`, `1` = `Output`, `2` = `Io`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Input => 0,
            Self::Output => 1,
            Self::Io => 2,
        }
    }
}

/// Whether `FOR INITIAL` was specified on an `INPUT` or `I-O` `CD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirCommInitialMode {
    /// Non-`INITIAL` descriptor.
    #[default]
    Standard,
    /// `FOR INITIAL` descriptor auto-populated from the invoking MCS queue.
    Initial,
}

impl HirCommInitialMode {
    /// Encodes this initial mode into its runtime C-ABI code (`0` = `Standard`, `1` = `Initial`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Standard => 0,
            Self::Initial => 1,
        }
    }
}

/// Resolved `CD` communication description metadata attached to [`crate::HirProgram::comm_cds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirCommCd {
    /// Primary `01 <cd-name>` storage [`DataItemId`].
    pub cd_item: DataItemId,
    /// Direction (`Input`, `Output`, or `Io`).
    pub direction: HirCommDirection,
    /// `Standard` vs `Initial` initiation mode.
    pub initial: HirCommInitialMode,
    /// `DESTINATION TABLE OCCURS` capacity (`1` for non-table / input / I-O `CD`s).
    pub dest_occurs: u32,
    /// Declaration source span.
    pub span: SourceSpan,
}

/// Toggle action (`ENABLE` vs `DISABLE`) in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirCommToggleAction {
    /// `ENABLE` queue/terminal/destination.
    Enable,
    /// `DISABLE` queue/terminal/destination.
    Disable,
}

impl HirCommToggleAction {
    /// Encodes this action into its runtime C-ABI code (`0` = `Enable`, `1` = `Disable`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Enable => 0,
            Self::Disable => 1,
        }
    }
}

/// Endpoint qualifier on `ENABLE` / `DISABLE` in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirCommEndpointMode {
    /// `INPUT cd-name` queue mode.
    InputQueue,
    /// `INPUT TERMINAL cd-name` terminal mode.
    InputTerminal,
    /// `I-O TERMINAL cd-name` bidirectional terminal mode.
    IoTerminal,
    /// `OUTPUT cd-name` destination mode.
    OutputDestination,
}

impl HirCommEndpointMode {
    /// Encodes this endpoint mode into its runtime C-ABI code (`0..=3`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::InputQueue => 0,
            Self::InputTerminal => 1,
            Self::IoTerminal => 2,
            Self::OutputDestination => 3,
        }
    }
}

/// Delivery granularity (`MESSAGE` vs `SEGMENT`) on `RECEIVE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirCommReceiveUnit {
    /// Coalesce `ESI` segments up to `EMI` / `EGI`.
    Message,
    /// Deliver individual `ESI` / `EMI` / `EGI` segments.
    Segment,
}

impl HirCommReceiveUnit {
    /// Encodes this receive granularity into its runtime C-ABI code (`0` = `Message`, `1` = `Segment`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Message => 0,
            Self::Segment => 1,
        }
    }
}

/// Lowered `WITH` indicator on `SEND`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirCommSendIndicator {
    /// No `WITH` phrase (partial segment `'0'`).
    None,
    /// `WITH ESI` (`'1'`).
    Esi,
    /// `WITH EMI` (`'2'`).
    Emi,
    /// `WITH EGI` (`'3'`).
    Egi,
    /// `WITH identifier` (`0..=3` evaluated dynamically).
    Dynamic(HirExpr),
}

/// Resolved HIR statement for the ANSI COBOL-68 / 74 / 85 Communications Module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirCommStmt {
    /// `ENABLE` / `DISABLE` communication endpoint.
    EnableDisable {
        /// `Enable` vs `Disable`.
        action: HirCommToggleAction,
        /// Queue/terminal/output endpoint mode.
        mode: HirCommEndpointMode,
        /// Resolved `CD` descriptor metadata.
        cd: HirCommCd,
        /// Storage place of the `01 <cd-name>` buffer.
        cd_place: HirPlace,
        /// Optional password expression (`[WITH] KEY expr`).
        key: Option<HirExpr>,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `SEND` message or segment through an `OUTPUT` or `I-O` `CD`.
    Send {
        /// Resolved `CD` descriptor metadata.
        cd: HirCommCd,
        /// Storage place of the `01 <cd-name>` buffer.
        cd_place: HirPlace,
        /// Optional `FROM` payload expression.
        from: Option<HirExpr>,
        /// Segment/message/group delimiter indicator.
        indicator: HirCommSendIndicator,
        /// Optional `BEFORE/AFTER ADVANCING` line-count expression evaluated at send time.
        advancing_lines: Option<HirExpr>,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `RECEIVE` message or segment from an `INPUT` or `I-O` `CD`.
    Receive {
        /// Resolved `CD` descriptor metadata.
        cd: HirCommCd,
        /// Storage place of the `01 <cd-name>` buffer.
        cd_place: HirPlace,
        /// `Message` vs `Segment` granularity.
        unit: HirCommReceiveUnit,
        /// Target receiving place (`INTO identifier`).
        into: HirPlace,
        /// Statements executed when valid queue has no message/segment.
        no_data: Vec<HirStmt>,
        /// Statements executed when a message/segment is delivered.
        with_data: Vec<HirStmt>,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `PURGE` partial or queued segments on a `CD`.
    Purge {
        /// Resolved `CD` descriptor metadata.
        cd: HirCommCd,
        /// Storage place of the `01 <cd-name>` buffer.
        cd_place: HirPlace,
        /// Statement source span.
        span: SourceSpan,
    },
    /// `ACCEPT cd-name [MESSAGE] COUNT`.
    AcceptCount {
        /// Resolved `CD` descriptor metadata.
        cd: HirCommCd,
        /// Storage place of the `01 <cd-name>` buffer.
        cd_place: HirPlace,
        /// Statement source span.
        span: SourceSpan,
    },
}

impl HirCommStmt {
    /// Returns the source span covering this HIR Communications Module statement.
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
