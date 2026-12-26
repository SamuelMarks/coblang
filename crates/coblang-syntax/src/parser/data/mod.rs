//! `DATA DIVISION` section, `FD`/`SD`/`RD`, `SCREEN`, and arbitrary-order `01`..`88` entry parser.

/// Submodule `entry_clauses` of `data`.
mod entry_clauses;
/// Submodule `sections` of `data`.
mod sections;
/// Submodule `typedef_and_value` of `data`.
mod typedef_and_value;
/// Submodule `validate_clauses` of `data`.
mod validate_clauses;

use crate::ast::{
    ExternalLinkage, FdSyntaxMeta, FigurativeValue, GlobalVisibility, LinageSpec, RecordSizeClause,
};
use coblang_common::{SourceSpan, SymbolId};

/// Maps a canonical uppercase COBOL word to its [`FigurativeValue`], if it is a figurative constant.
///
/// # Arguments
///
/// * `word` - Canonical uppercase word.
#[must_use]
pub(crate) fn match_figurative_word(word: &str) -> Option<FigurativeValue> {
    match word {
        "ZERO" | "ZEROS" | "ZEROES" => Some(FigurativeValue::Zero),
        "SPACE" | "SPACES" => Some(FigurativeValue::Space),
        "HIGH-VALUE" | "HIGH-VALUES" => Some(FigurativeValue::HighValue),
        "LOW-VALUE" | "LOW-VALUES" => Some(FigurativeValue::LowValue),
        "QUOTE" | "QUOTES" => Some(FigurativeValue::Quote),
        "NULL" | "NULLS" => Some(FigurativeValue::Null),
        _ => None,
    }
}

/// Checks if `w` is an unadorned `USAGE` representation keyword (`COMP`, `COMP-3`, `COMP-5`, `BINARY`, etc.).
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
pub(crate) fn is_bare_usage_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "DISPLAY"
                | "DISPLAY-1"
                | "NATIONAL"
                | "UTF-8"
                | "BINARY"
                | "COMP"
                | "COMPUTATIONAL"
                | "COMP-1"
                | "COMPUTATIONAL-1"
                | "COMP-2"
                | "COMPUTATIONAL-2"
                | "COMP-3"
                | "COMPUTATIONAL-3"
                | "COMP-4"
                | "COMPUTATIONAL-4"
                | "COMP-5"
                | "COMPUTATIONAL-5"
                | "COMP-6"
                | "COMPUTATIONAL-6"
                | "COMP-X"
                | "COMPUTATIONAL-X"
                | "COMP-N"
                | "COMPUTATIONAL-N"
                | "COMP-9"
                | "COMPUTATIONAL-9"
                | "COMP-10"
                | "COMPUTATIONAL-10"
                | "COMP-15"
                | "COMPUTATIONAL-15"
                | "PACKED-DECIMAL"
                | "FLOAT-SHORT"
                | "FLOAT-LONG"
                | "FLOAT-EXTENDED"
                | "FLOAT-DECIMAL-16"
                | "FLOAT-DECIMAL-34"
                | "BINARY-CHAR"
                | "BINARY-SHORT"
                | "BINARY-INT"
                | "BINARY-LONG"
                | "BINARY-DOUBLE"
                | "BINARY-LONG-LONG"
                | "BINARY-C-LONG"
                | "SIGNED-CHAR"
                | "UNSIGNED-CHAR"
                | "SIGNED-SHORT"
                | "UNSIGNED-SHORT"
                | "SIGNED-INT"
                | "UNSIGNED-INT"
                | "SIGNED-LONG"
                | "UNSIGNED-LONG"
                | "BIT"
                | "INDEX"
                | "POINTER"
                | "PROGRAM-POINTER"
                | "PROCEDURE-POINTER"
                | "FUNCTION-POINTER"
                | "ASYNC-HANDLE"
                | "OBJECT"
        )
    )
}

/// Tracks whether `EXTERNAL-FORM` was declared on the active `DataEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalFormPresence {
    /// Entry does not carry `EXTERNAL-FORM`.
    Absent,
    /// Entry carries `EXTERNAL-FORM`.
    Present,
}

/// Mutable accumulator for clauses parsed inside a single `FD` or `SD` header.
#[derive(Debug)]
struct FdEntryClauseAccum {
    /// `IS EXTERNAL [AS alias]` linkage specifier.
    external: ExternalLinkage,
    /// `IS GLOBAL` visibility specifier.
    global: GlobalVisibility,
    /// Optional `RECORD CONTAINS / IS VARYING` size clause.
    record_size: Option<RecordSizeClause>,
    /// Optional `LINAGE IS` page-body layout clause.
    linage: Option<LinageSpec>,
    /// Referenced report names in `REPORT IS / REPORTS ARE`.
    reports: Vec<SymbolId>,
    /// `(report_sym, span)` pairs for `REPORT IS / REPORTS ARE`.
    report_spans: Vec<(SymbolId, SourceSpan)>,
    /// Span of `LABEL RECORD(S)`, if present.
    label_records_span: Option<SourceSpan>,
    /// Span of `DATA RECORD(S)`, if present.
    data_records_span: Option<SourceSpan>,
    /// Span of `RECORD CONTAINS / IS VARYING`, if present.
    record_clause_span: Option<SourceSpan>,
    /// Optional `CODE-SET IS` alphabet symbol.
    code_set: Option<SymbolId>,
    /// Auxiliary `FD`/`SD` syntax validation metadata.
    syntax_meta: FdSyntaxMeta,
    /// Whether an EOF missing-name diagnostic was already emitted by `REPORT IS`.
    emitted_eof_err: bool,
}

/// Parenthesis depth and operand-expectation state while scanning a `78` / `01 CONSTANT` expression.
#[derive(Debug)]
struct ConstExprScanState {
    /// Current open-parenthesis nesting depth.
    paren_depth: i32,
    /// Whether the next token is expected to be an operand or unary prefix.
    expect_operand: bool,
    /// Whether a syntax error has already been emitted for this constant expression.
    had_err: bool,
}
