//! Structured compiler diagnostic records and GCC/`cobc`-compatible text emitter.

use std::fmt::Write as _;

use coblang_common::{DiagnosticSeverity, Result, SourceSpan};

use crate::dialect_conf::RelaxedSyntaxMode;
use crate::source_map::SourceMap;
use crate::warning::{WarningGroup, WarningPolicy};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Strongly-typed compiler diagnostic identifier code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticCode {
    /// `E0001` — Preprocessor, continuation, copybook, or CDF error.
    E0001Preprocessor,
    /// `E0002` — Lexical token or literal syntax error.
    E0002Lexical,
    /// `E0003` — Division, clause, or statement grammar error.
    E0003Syntax,
    /// `E0004` — Undefined data item, file, or procedure symbol.
    E0004UndefinedSymbol,
    /// `E0005` — Ambiguous qualified identifier reference.
    E0005AmbiguousSymbol,
    /// `E0006` — Invalid `PICTURE` string specification.
    E0006InvalidPicture,
    /// `E0007` — Invalid storage hierarchy, `REDEFINES`, `RENAMES`, or `OCCURS` layout.
    E0007InvalidLayout,
    /// `E0008` — Operand category or signature mismatch.
    E0008TypeMismatch,
    /// `E0009` — Construct prohibited by active dialect configuration (`unconformable`).
    E0009DialectUnconformable,
    /// `W0001` — Archaic COBOL feature warning.
    W0001Archaic,
    /// `W0002` — Obsolete COBOL feature warning.
    W0002Obsolete,
    /// `W0003` — `REDEFINES` size/alignment warning.
    W0003Redefinition,
    /// `W0004` — Potential value truncation warning.
    W0004Truncate,
    /// `W0005` — Sequence area or column-72 overflow warning.
    W0005SourceLayout,
    /// `W0006` — General dialect or semantic warning.
    W0006GeneralWarning,
}

impl DiagnosticCode {
    /// Returns the short alphanumeric diagnostic identifier (e.g. `"E0001"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::E0001Preprocessor => "E0001",
            Self::E0002Lexical => "E0002",
            Self::E0003Syntax => "E0003",
            Self::E0004UndefinedSymbol => "E0004",
            Self::E0005AmbiguousSymbol => "E0005",
            Self::E0006InvalidPicture => "E0006",
            Self::E0007InvalidLayout => "E0007",
            Self::E0008TypeMismatch => "E0008",
            Self::E0009DialectUnconformable => "E0009",
            Self::W0001Archaic => "W0001",
            Self::W0002Obsolete => "W0002",
            Self::W0003Redefinition => "W0003",
            Self::W0004Truncate => "W0004",
            Self::W0005SourceLayout => "W0005",
            Self::W0006GeneralWarning => "W0006",
        }
    }
}

/// Secondary `note:` attachment associated with a primary [`Diagnostic`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticNote {
    /// Optional source span where the note applies.
    pub span: Option<SourceSpan>,
    /// Explanatory note message.
    pub message: String,
}

/// Structured compiler diagnostic with optional primary span, warning group, and notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Initial severity (`Error`, `Warning`, or `Note`).
    pub severity: DiagnosticSeverity,
    /// Strongly-typed diagnostic code.
    pub code: DiagnosticCode,
    /// Optional primary byte span inside [`SourceMap`].
    pub primary_span: Option<SourceSpan>,
    /// Primary human-readable diagnostic message.
    pub message: String,
    /// Supplemental `note:` attachments.
    pub notes: Vec<DiagnosticNote>,
    /// Controlling [`WarningGroup`] when this diagnostic is policy-governed.
    pub warning_group: Option<WarningGroup>,
}

impl Diagnostic {
    /// Creates a hard error [`Diagnostic`].
    ///
    /// # Arguments
    ///
    /// * `code` - Error [`DiagnosticCode`].
    /// * `span` - Optional primary [`SourceSpan`].
    /// * `message` - Primary diagnostic message.
    #[must_use]
    pub const fn error(code: DiagnosticCode, span: Option<SourceSpan>, message: String) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            code,
            primary_span: span,
            message,
            notes: Vec::new(),
            warning_group: None,
        }
    }

    /// Creates a policy-governed warning [`Diagnostic`].
    ///
    /// # Arguments
    ///
    /// * `code` - Warning [`DiagnosticCode`].
    /// * `group` - Controlling [`WarningGroup`].
    /// * `span` - Optional primary [`SourceSpan`].
    /// * `message` - Primary diagnostic message.
    #[must_use]
    pub const fn warning(
        code: DiagnosticCode,
        group: WarningGroup,
        span: Option<SourceSpan>,
        message: String,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code,
            primary_span: span,
            message,
            notes: Vec::new(),
            warning_group: Some(group),
        }
    }

    /// Appends a supplemental [`DiagnosticNote`] and returns the updated [`Diagnostic`].
    ///
    /// # Arguments
    ///
    /// * `span` - Optional span for the note.
    /// * `message` - Note message text.
    #[must_use]
    pub fn with_note(mut self, span: Option<SourceSpan>, message: String) -> Self {
        self.notes.push(DiagnosticNote { span, message });
        self
    }
}

/// Collector that filters, promotes, caps, and renders compiler [`Diagnostic`]s.
#[derive(Debug, Clone)]
pub struct DiagnosticSink {
    /// Active warning suppression/promotion policy.
    warning_policy: WarningPolicy,
    /// Maximum hard errors collected before further errors are dropped (`-fmax-errors`).
    max_errors: usize,
    /// Maximum total diagnostic entries (`Error` + `Warning` + `Note`) retained in memory.
    max_items: usize,
    /// Retained diagnostics in emission order.
    items: Vec<Diagnostic>,
    /// Count of retained `Error`-severity diagnostics.
    error_count: usize,
    /// Count of retained `Warning`-severity diagnostics.
    warning_count: usize,
}

impl DiagnosticSink {
    /// Creates a new [`DiagnosticSink`] with a bounded total diagnostic capacity.
    ///
    /// # Arguments
    ///
    /// * `warning_policy` - Active [`WarningPolicy`].
    /// * `max_errors` - Maximum hard errors to record (`>= 1` in normal operation).
    #[must_use]
    pub const fn new(warning_policy: WarningPolicy, max_errors: usize) -> Self {
        let scaled = max_errors.saturating_mul(4);
        let max_items = if scaled < 256 { 256 } else { scaled };
        Self::with_limits(warning_policy, max_errors, max_items)
    }

    /// Creates a new [`DiagnosticSink`] with explicit `max_errors` and `max_items` ceilings.
    ///
    /// # Arguments
    ///
    /// * `warning_policy` - Active [`WarningPolicy`].
    /// * `max_errors` - Maximum hard errors to record.
    /// * `max_items` - Maximum total diagnostic entries (`Error`, `Warning`, or `Note`) retained.
    #[must_use]
    pub const fn with_limits(
        warning_policy: WarningPolicy,
        max_errors: usize,
        max_items: usize,
    ) -> Self {
        Self {
            warning_policy,
            max_errors,
            max_items,
            items: Vec::new(),
            error_count: 0,
            warning_count: 0,
        }
    }

    /// Filters, promotes, and records `diag` according to [`WarningPolicy`], `max_errors`, and `max_items`.
    ///
    /// # Arguments
    ///
    /// * `diag` - Candidate diagnostic to emit.
    pub fn emit(&mut self, mut diag: Diagnostic) {
        if self.items.len() >= self.max_items {
            return;
        }
        if let Some(group) = diag.warning_group {
            let Some(effective) = self.warning_policy.classify(group) else {
                return;
            };
            diag.severity = effective;
        }

        match diag.severity {
            DiagnosticSeverity::Error => {
                if self.error_count >= self.max_errors {
                    return;
                }
                self.error_count += 1;
            }
            DiagnosticSeverity::Warning => {
                self.warning_count += 1;
            }
            DiagnosticSeverity::Note => {}
        }
        self.items.push(diag);
    }

    /// Returns `true` if at least one hard `Error` diagnostic was recorded.
    #[must_use]
    pub const fn has_errors(&self) -> bool {
        self.error_count > 0
    }

    /// Returns the number of recorded `Error` diagnostics.
    #[must_use]
    pub const fn error_count(&self) -> usize {
        self.error_count
    }

    /// Returns the number of recorded `Warning` diagnostics.
    #[must_use]
    pub const fn warning_count(&self) -> usize {
        self.warning_count
    }

    /// Returns a reference to the active [`WarningPolicy`].
    #[must_use]
    pub const fn warning_policy(&self) -> &WarningPolicy {
        &self.warning_policy
    }

    /// Returns a slice of all recorded [`Diagnostic`]s.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.items
    }

    /// Emits a syntax diagnostic as a hard [`DiagnosticCode::E0003Syntax`] error under
    /// [`RelaxedSyntaxMode::Strict`], or as a [`WarningGroup::Others`] warning under
    /// [`RelaxedSyntaxMode::Relaxed`].
    ///
    /// # Arguments
    ///
    /// * `mode` - Active strict vs relaxed syntax mode.
    /// * `span` - Optional primary [`SourceSpan`].
    /// * `message` - Diagnostic message text.
    pub fn emit_syntax_with_relaxation(
        &mut self,
        mode: RelaxedSyntaxMode,
        span: Option<SourceSpan>,
        message: String,
    ) {
        match mode {
            RelaxedSyntaxMode::Strict => {
                self.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    span,
                    message,
                ));
            }
            RelaxedSyntaxMode::Relaxed => {
                self.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    span,
                    message,
                ));
            }
        }
    }

    /// Downgrades any `Error` diagnostics recorded at or after `start_idx` into warnings governed by `group`.
    ///
    /// # Arguments
    ///
    /// * `start_idx` - Starting index in `self.diagnostics()`.
    /// * `group` - Controlling [`WarningGroup`] for downgraded diagnostics.
    pub fn downgrade_errors_since(&mut self, start_idx: usize, group: WarningGroup) {
        let effective = self.warning_policy.classify(group);
        let prefix_len = start_idx.min(self.items.len());
        let tail = self.items.split_off(prefix_len);
        for mut diag in tail {
            if diag.severity == DiagnosticSeverity::Error {
                self.error_count = self.error_count.saturating_sub(1);
                let Some(sev) = effective else {
                    continue;
                };
                diag.severity = sev;
                diag.warning_group = Some(group);
                if sev == DiagnosticSeverity::Error {
                    self.error_count += 1;
                } else {
                    diag.code = DiagnosticCode::W0006GeneralWarning;
                    self.warning_count += 1;
                }
            }
            self.items.push(diag);
        }
    }

    /// Downgrades pre-emitted empty-file errors under `group` and attaches `fallback_span`.
    ///
    /// # Arguments
    ///
    /// * `group` - Controlling [`WarningGroup`] for downgraded diagnostics.
    /// * `fallback_span` - File-start [`SourceSpan`] assigned to spanless diagnostics.
    pub fn downgrade_empty_unit_errors(&mut self, group: WarningGroup, fallback_span: SourceSpan) {
        self.downgrade_errors_since(0, group);
        for diag in &mut self.items {
            if diag.primary_span.is_none() {
                diag.primary_span = Some(fallback_span);
                diag.message.push_str(" - assumed");
            }
        }
    }

    /// Renders all recorded diagnostics in canonical GCC/`cobc` single-line format.
    ///
    /// Each primary diagnostic renders as `{file}:{line}:{col}: {error|warning|note}: {msg}`
    /// (or `coblang: {error|warning|note}: {msg}` when spanless), followed by any expansion
    /// trace notes and explicit [`DiagnosticNote`] entries.
    ///
    /// # Arguments
    ///
    /// * `source_map` - [`SourceMap`] used to resolve spans and expansion chains.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if a span references an unregistered file/offset.
    pub fn render_all(&self, source_map: &SourceMap) -> Result<String> {
        let mut out = String::new();
        for diag in &self.items {
            render_single_line(
                &mut out,
                source_map,
                diag.primary_span,
                diag.severity,
                &diag.message,
            )?;
            if let Some(span) = diag.primary_span {
                for (call_loc, kind) in source_map.unwind_expansion_chain(span)? {
                    let _ignored = write!(
                        out,
                        "{}: note: {}{LF}",
                        call_loc.to_header_prefix(),
                        kind.diagnostic_note_text()
                    );
                }
            }
            for note in &diag.notes {
                render_single_line(
                    &mut out,
                    source_map,
                    note.span,
                    DiagnosticSeverity::Note,
                    &note.message,
                )?;
            }
        }
        Ok(out)
    }
}

/// Formats one `{prefix}: {severity}: {message}` line into `out`.
///
/// # Arguments
///
/// * `out` - Destination buffer.
/// * `source_map` - Source map for span lookup.
/// * `span` - Optional source span.
/// * `severity` - Rendered diagnostic severity.
/// * `message` - Message text.
///
/// # Errors
///
/// Propagates span resolution errors from `source_map`.
fn render_single_line(
    out: &mut String,
    source_map: &SourceMap,
    span: Option<SourceSpan>,
    severity: DiagnosticSeverity,
    message: &str,
) -> Result<()> {
    if let Some(sp) = span {
        let loc = source_map.resolve_span(sp)?;
        let _ignored = write!(
            out,
            "{}: {}: {message}{LF}",
            loc.to_header_prefix(),
            severity.as_str()
        );
    } else {
        let _ignored = write!(out, "coblang: {}: {message}{LF}", severity.as_str());
    }
    Ok(())
}

#[cfg(test)]
/// Unit tests for [`DiagnosticSink`] relaxation and error-downgrade helpers.
mod tests {
    use super::*;

    /// Exercises [`DiagnosticSink::emit_syntax_with_relaxation`] and [`DiagnosticSink::downgrade_errors_since`].
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn relaxation_and_downgrade_branches() {
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 16);
        assert_eq!(
            sink.warning_policy().classify(WarningGroup::Others),
            Some(DiagnosticSeverity::Warning)
        );
        sink.emit_syntax_with_relaxation(RelaxedSyntaxMode::Strict, None, String::from("strict"));
        sink.emit_syntax_with_relaxation(RelaxedSyntaxMode::Relaxed, None, String::from("relaxed"));
        assert_eq!(sink.error_count(), 1);
        assert_eq!(sink.warning_count(), 1);

        // Downgrade to active warning group, keeping non-error items intact.
        sink.downgrade_errors_since(0, WarningGroup::Others);
        assert_eq!(sink.error_count(), 0);
        assert_eq!(sink.warning_count(), 2);

        // Downgrade when group is promoted to error via -Werror=others.
        let mut werr_pol = WarningPolicy::new();
        assert!(werr_pol.apply_cli_flag("-Werror=others").is_ok());
        let mut werr_sink = DiagnosticSink::new(werr_pol, 16);
        werr_sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            None,
            String::from("err"),
        ));
        werr_sink.downgrade_errors_since(0, WarningGroup::Others);
        assert_eq!(werr_sink.error_count(), 1);

        // Downgrade when group is suppressed via -w drops the error completely.
        let mut sup_pol = WarningPolicy::new();
        assert!(sup_pol.apply_cli_flag("-w").is_ok());
        let mut sup_sink = DiagnosticSink::new(sup_pol, 16);
        sup_sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            None,
            String::from("dropped"),
        ));
        sup_sink.downgrade_errors_since(0, WarningGroup::Others);
        assert_eq!(sup_sink.error_count(), 0);
        assert_eq!(sup_sink.diagnostics().len(), 0);

        // Downgrade pre-emitted empty-unit errors with fallback span attachment.
        let fb_span = SourceSpan::new(
            coblang_common::FileId::new(1),
            coblang_common::ByteOffset::ZERO,
            coblang_common::ByteLength::ZERO,
            coblang_common::ExpansionId::ROOT,
        );
        let mut emp_sink = DiagnosticSink::new(WarningPolicy::new(), 16);
        emp_sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            None,
            String::from("PROGRAM-ID header missing"),
        ));
        emp_sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(fb_span),
            String::from("spanned"),
        ));
        emp_sink.downgrade_empty_unit_errors(WarningGroup::Others, fb_span);
        assert_eq!(emp_sink.error_count(), 0);
        assert_eq!(emp_sink.warning_count(), 2);
        assert_eq!(
            emp_sink.diagnostics().first().map(|d| d.message.as_str()),
            Some("PROGRAM-ID header missing - assumed")
        );
    }
}
