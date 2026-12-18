//! Typed AST nodes for ISO-2023 `ASYNC`, `WAIT`, and MCS verbs.

use coblang_common::SourceSpan;

use super::proc_div::{CallArg, CallReturning, DataRef, EventHandlers, Expr, QualifiedName, Stmt};

/// Handle target or `DETACH` disposition on `CALL ... ASYNC` and `PERFORM ... ASYNC`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncTargetAst {
    /// Stores the asynchronous task handle into `USAGE ASYNC-HANDLE` data-ref (`ASYNC [IN] handle`).
    Handle(DataRef),
    /// Fire-and-forget detached task (`ASYNC DETACH` or bare `ASYNC`).
    Detached,
}

/// Target body of a `PERFORM ... ASYNC` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncPerformTargetAst {
    /// Out-of-line procedure range (`PERFORM proc-1 [THRU proc-2] ASYNC ...`).
    OutOfLine {
        /// Starting paragraph/section name.
        start: QualifiedName,
        /// Optional `THRU` ending paragraph/section name.
        thru: Option<QualifiedName>,
    },
    /// Inline statement block (`PERFORM ASYNC ... <stmts> END-PERFORM`).
    Inline {
        /// Inline statements executed asynchronously.
        body: Vec<Stmt>,
    },
}

/// Conversation lifecycle disposition on ISO/IEC 1989:2023 MCS `SEND` and `RECEIVE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McsConvActionAst {
    /// Stateless exchange or continue active conversation without lifecycle modifier.
    None,
    /// `KEEPING [CONVERSATION]` (opens or retains active conversation).
    Keeping,
    /// `ENDING [CONVERSATION]` (closes conversation upon completion).
    Ending,
}

/// Blocking wait mode on ISO/IEC 1989:2023 MCS `SEND` and `RECEIVE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McsWaitModeAst {
    /// `WITH NO WAIT` (non-blocking poll).
    NoWait,
    /// `WITH WAIT` without timeout expression.
    WaitDefault,
    /// `WITH WAIT expr` timeout in seconds.
    WaitSeconds(Expr),
}

/// ISO/IEC 1989:2023 `CALL ... ASYNC` statement AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncCallStmtAst {
    /// Invoked subprogram name or `PROGRAM-POINTER` expression.
    pub callee: Expr,
    /// Ordered `USING` arguments.
    pub args: Vec<CallArg>,
    /// `RETURNING` / `GIVING` disposition.
    pub returning: CallReturning,
    /// Target `ASYNC-HANDLE` or `DETACH` specification.
    pub target: AsyncTargetAst,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub handlers: EventHandlers,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 `PERFORM ... ASYNC` statement AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncPerformStmtAst {
    /// Out-of-line procedure range or inline statement block.
    pub body: AsyncPerformTargetAst,
    /// Target `ASYNC-HANDLE` or `DETACH` specification.
    pub target: AsyncTargetAst,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 `WAIT FOR handle-1 ...` synchronization statement AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncWaitStmtAst {
    /// One or more `USAGE ASYNC-HANDLE` data references.
    pub handles: Vec<DataRef>,
    /// Optional `COUNT [IN] data-ref` receiving item.
    pub count_into: Option<DataRef>,
    /// Optional `COMPLETED [INTO data-ref]` receiving item.
    pub completed_into: Option<DataRef>,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub handlers: EventHandlers,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 Message Control System `SEND` statement AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McsSendStmtAst {
    /// Optional destination endpoint/tag expression (`TO expr`).
    pub destination: Option<Expr>,
    /// Outgoing message payload expression (`FROM expr`).
    pub source: Option<Expr>,
    /// Optional conversation handle reference (`CONVERSATION [IN] ref`).
    pub conversation: Option<DataRef>,
    /// `KEEPING` / `ENDING` conversation flag.
    pub conv_action: McsConvActionAst,
    /// `WITH [NO] WAIT` mode.
    pub wait_mode: McsWaitModeAst,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub handlers: EventHandlers,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 Message Control System `RECEIVE` statement AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McsReceiveStmtAst {
    /// Optional source endpoint/tag expression (`FROM expr`).
    pub source: Option<Expr>,
    /// Receiving message buffer reference (`INTO ref`).
    pub destination: Option<DataRef>,
    /// Optional conversation handle reference (`CONVERSATION [IN] ref`).
    pub conversation: Option<DataRef>,
    /// `KEEPING` / `ENDING` conversation flag.
    pub conv_action: McsConvActionAst,
    /// `WITH [NO] WAIT` mode.
    pub wait_mode: McsWaitModeAst,
    /// `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
    pub handlers: EventHandlers,
    /// Statement source span.
    pub span: SourceSpan,
}

/// ISO/IEC 1989:2023 statement variants carried inside [`Stmt::Cobol2023`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cobol2023StmtAst {
    /// `CALL ... ASYNC [IN handle | DETACH]`.
    AsyncCall(AsyncCallStmtAst),
    /// `PERFORM ... ASYNC [IN handle | DETACH]`.
    AsyncPerform(AsyncPerformStmtAst),
    /// `WAIT FOR handle-1 ...`.
    AsyncWait(AsyncWaitStmtAst),
    /// ISO-2023 MCS `SEND TO ... FROM ...`.
    McsSend(McsSendStmtAst),
    /// ISO-2023 MCS `RECEIVE [FROM ...] INTO ...`.
    McsReceive(McsReceiveStmtAst),
}

impl Cobol2023StmtAst {
    /// Returns the enclosing [`SourceSpan`] of this COBOL-2023 statement.
    #[must_use]
    pub const fn span(&self) -> SourceSpan {
        match self {
            Self::AsyncCall(s) => s.span,
            Self::AsyncPerform(s) => s.span,
            Self::AsyncWait(s) => s.span,
            Self::McsSend(s) => s.span,
            Self::McsReceive(s) => s.span,
        }
    }
}
