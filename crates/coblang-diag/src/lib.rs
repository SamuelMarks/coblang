//! Expansion-aware source maps, GCC/cobc-compatible diagnostics, and dialect configurations.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Pure-Rust SBCS/MBCS character-set transcoding engine (`EBCDIC`, `ISO-8859`, `Shift_JIS`, `EUC-JP`, `GB18030`, `Big5`, `UTF-16`/`32`).
pub mod codepage;
/// Strongly-typed COBOL dialect policies and `.conf` configuration loader.
pub mod dialect_conf;
/// Built-in EBCDIC<->ASCII translation tables and `.ttbl` custom table parser.
pub mod ebcdic_table;
/// Structured compiler diagnostic records and GCC/`cobc`-compatible text emitter.
pub mod emitter;
/// Case-folding COBOL word interner preserving raw identifier spelling.
pub mod interner;
/// Byte-exact source file table and `COPY` / `REPLACE` / CDF expansion backtraces.
pub mod source_map;
/// Compiler warning groups and `-W*` / `-Werror` CLI flag state machine.
pub mod warning;

pub use codepage::{
    NoFallbackCodepagePort, SUPPORTED_CODEPAGES_HINT, SystemCodepageFallbackPort,
    UnmappedCodepagePolicy, decode_codepage_to_utf8, decode_named_codepage_to_utf8,
    ebcdic_translation_tables_for_codepage, encode_utf8_to_codepage, encode_utf8_to_named_codepage,
    resolve_codepage_or_err, sbcs_to_bmp_table, transcode_codepage_bytes,
};
pub use dialect_conf::{
    AreaCheckMode, AssignClauseDefault, BinaryByteOrder, BinarySizePolicy, BoundCheckToggle,
    CliIntrinsicImportMode, ConstantFoldingMode, CopyFoldMode, DefaultColSeqMode, DialectConfig,
    DisplayFormatMode, DisplaySignMode, DpcInDataMode, ExplicitSyntaxRelaxation,
    FeatureDisposition, InitialBoundsChecks, OdoComplexity, OdoSlidePolicy,
    PartialReplaceLiteralMode, PerformReturnStyle, RedefinesChainPolicy, RefModZeroLengthPolicy,
    RelaxedSyntaxMode, ScreenConflictPolicy, ScreenSectionRules, StandardEraProfile,
    StickyLinkageMode, SubscriptCheckScope, TruncationMode, XmlParseMode,
};
pub use ebcdic_table::{DEFAULT_EBCDIC_TO_ASCII, EbcdicTranslationTables, InternalCharsetMode};
pub use emitter::{Diagnostic, DiagnosticCode, DiagnosticNote, DiagnosticSink};
pub use interner::SymbolInterner;
pub use source_map::{ExpansionKind, ExpansionRecord, SourceFile, SourceMap};
pub use warning::{WarningGroup, WarningPolicy};
