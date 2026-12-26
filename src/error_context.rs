//! Strongly-typed diagnostic locus, target-triple, and subprocess-status payloads for [`crate::CoblangError`].

#![deny(clippy::indexing_slicing)]

use std::path::PathBuf;

use crate::domain::WasmTargetTripleKind;
use crate::span::{ColumnNumber, LineNumber, ResolvedLocation};

/// Strongly-typed `file:line:column` source locus attached to lowering and embedded-preprocessing errors.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceLocus {
    /// Source, copybook, or synthetic (`<module>`) file path.
    pub file: PathBuf,
    /// Validated one-based source line number.
    pub line: LineNumber,
    /// Validated one-based source column number.
    pub column: ColumnNumber,
}

impl SourceLocus {
    /// Constructs a [`SourceLocus`] from explicit file, line, and column coordinates.
    ///
    /// # Arguments
    ///
    /// * `file` - Source, copybook, or synthetic file path.
    /// * `line` - Validated one-based line number.
    /// * `column` - Validated one-based column number.
    #[must_use]
    pub fn new(file: impl Into<PathBuf>, line: LineNumber, column: ColumnNumber) -> Self {
        Self {
            file: file.into(),
            line,
            column,
        }
    }

    /// Constructs a synthetic `1:1` [`SourceLocus`] for module-level or unresolved spans.
    ///
    /// # Arguments
    ///
    /// * `label` - Synthetic pseudo-path label (e.g. `"<module>"` or `"<exec>"`).
    #[must_use]
    pub fn synthetic(label: impl Into<PathBuf>) -> Self {
        Self::new(label, LineNumber::ONE, ColumnNumber::ONE)
    }
}

impl From<&ResolvedLocation> for SourceLocus {
    /// Converts a [`ResolvedLocation`] reference into an owned [`SourceLocus`].
    ///
    /// # Arguments
    ///
    /// * `loc` - Resolved source-map location.
    fn from(loc: &ResolvedLocation) -> Self {
        Self::new(&loc.file_path, loc.line, loc.column)
    }
}

impl core::fmt::Display for SourceLocus {
    /// Formats the locus in canonical `file:line:column` notation.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}:{}:{}", self.file.display(), self.line, self.column)
    }
}

/// Strongly-typed LLVM target triple descriptor attached to codegen, pass-pipeline, and debug-info errors.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetTriple(
    /// Canonical or caller-supplied LLVM target triple identifier.
    String,
);

impl TargetTriple {
    /// Constructs a [`TargetTriple`] wrapping `raw`.
    ///
    /// # Arguments
    ///
    /// * `raw` - LLVM target triple string (e.g. `"x86_64-unknown-linux-gnu"`).
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// Returns the underlying target triple string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for TargetTriple {
    /// Wraps a borrowed target triple string slice.
    ///
    /// # Arguments
    ///
    /// * `raw` - Borrowed target triple identifier.
    fn from(raw: &str) -> Self {
        Self(String::from(raw))
    }
}

impl From<String> for TargetTriple {
    /// Wraps an owned target triple string.
    ///
    /// # Arguments
    ///
    /// * `raw` - Owned target triple identifier.
    fn from(raw: String) -> Self {
        Self(raw)
    }
}

impl From<WasmTargetTripleKind> for TargetTriple {
    /// Converts a canonical [`WasmTargetTripleKind`] into its [`TargetTriple`].
    ///
    /// # Arguments
    ///
    /// * `kind` - WebAssembly target triple classification.
    fn from(kind: WasmTargetTripleKind) -> Self {
        Self(String::from(kind.canonical_triple_str()))
    }
}

impl core::fmt::Display for TargetTriple {
    /// Writes the target triple identifier directly to `f`.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Subprocess termination outcome recorded on external linker, optimizer, or WebAssembly runtime failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessExitStatus {
    /// Subprocess could not be spawned or was terminated by a signal without an integer exit code.
    Unavailable,
    /// Subprocess terminated with an explicit signed 32-bit operating-system status code.
    Code(
        /// Signed 32-bit process exit status reported by the host OS.
        i32,
    ),
}

impl ProcessExitStatus {
    /// Converts `std::process::ExitStatus::code()` (`Option<i32>`) into a [`ProcessExitStatus`].
    ///
    /// # Arguments
    ///
    /// * `code` - Optional integer exit status (`None` on spawn failure or signal termination).
    #[must_use]
    pub const fn from_option(code: Option<i32>) -> Self {
        match code {
            Some(raw) => Self::Code(raw),
            None => Self::Unavailable,
        }
    }

    /// Returns the numeric status code when present (`Some(code)`), or `None` for [`Self::Unavailable`].
    #[must_use]
    pub const fn code(self) -> Option<i32> {
        match self {
            Self::Code(raw) => Some(raw),
            Self::Unavailable => None,
        }
    }
}

impl From<Option<i32>> for ProcessExitStatus {
    /// Converts an `Option<i32>` exit code into [`ProcessExitStatus`].
    ///
    /// # Arguments
    ///
    /// * `code` - Optional integer exit status.
    fn from(code: Option<i32>) -> Self {
        Self::from_option(code)
    }
}

impl core::fmt::Display for ProcessExitStatus {
    /// Formats [`Self::Code`] as its decimal integer and [`Self::Unavailable`] as `"unavailable"`.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("unavailable"),
            Self::Code(raw) => write!(f, "{raw}"),
        }
    }
}
