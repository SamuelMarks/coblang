//! Pratt expression, `DataRef` subscript/refmod, and ANSI-85 abbreviated condition parser.

#![deny(clippy::indexing_slicing)]

/// Submodule `arith_expr` of `expr_cond`.
mod arith_expr;
/// Submodule `conditions` of `expr_cond`.
mod conditions;
/// Submodule `dataref` of `expr_cond`.
mod dataref;

use crate::ast::proc_div::Condition;
use coblang_common::SourceSpan;

/// Classifies whether a parsed condition node originated from a genuine boolean predicate or a bare expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CondOrigin {
    /// True boolean condition or already-diagnosed recovery node.
    Boolean,
    /// Bare non-boolean expression (`Literal`, `FunctionCall`, arithmetic, or known non-88 data item).
    NonBoolean(SourceSpan),
}

/// Tracks whether an abbreviated `AND` chain occurs at the root of a relation or after an `OR` branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbbrevParentOp {
    /// Initial abbreviated `AND` chain immediately following the relational operator.
    Initial,
    /// Abbreviated `AND` chain nested on the right-hand side of an `OR` branch.
    AfterOr,
}

/// Extracts the [`SourceSpan`] of a [`Condition`].
///
/// # Arguments
///
/// * `cond` - Condition reference.
#[must_use]
pub(crate) const fn condition_span(cond: &Condition) -> SourceSpan {
    match cond {
        Condition::ConditionRef(d) => d.span,
        Condition::Relation { span, .. }
        | Condition::ClassCheck { span, .. }
        | Condition::SignCheck { span, .. }
        | Condition::OmittedCheck { span, .. }
        | Condition::BooleanConst { span, .. }
        | Condition::Not { span, .. }
        | Condition::And { span, .. }
        | Condition::Xor { span, .. }
        | Condition::Or { span, .. } => *span,
    }
}

/// Vendor infix bit-shift operator keyword (`B-LEFT`, `B-RIGHT`, `B-SHIFT-L`, `B-SHIFT-R`, `B-SHIFT-LC`, `B-SHIFT-RC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BitShiftWordOp {
    /// Logical shift left (`B-LEFT`, `B-SHIFT-L`).
    Left,
    /// Logical shift right (`B-RIGHT`, `B-SHIFT-R`).
    Right,
    /// Circular rotate left (`B-SHIFT-LC`).
    RotateLeft,
    /// Circular rotate right (`B-SHIFT-RC`).
    RotateRight,
}
