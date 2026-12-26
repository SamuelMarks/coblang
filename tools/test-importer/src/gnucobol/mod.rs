//! GNU Autotest (`.at`) / M4 parser and `GnuCOBOL` (`tests/testsuite.src/`) importer.

/// Submodule `autotest_scanner` of `gnucobol`.
mod autotest_scanner;
/// Submodule `manifest_emitter` of `gnucobol`.
mod manifest_emitter;

use coblang_common::{Capability, TestManifest, TestStep, WorkspaceFile};
use std::collections::{BTreeMap, BTreeSet};

pub use self::autotest_scanner::{
    decode_quadrigraphs, extract_cobc_expected_diagnostics, import_autotest_file, parse_m4_calls,
};
pub use self::manifest_emitter::{import_gnucobol_tree, shell_like_split};

/// Upstream `GnuCOBOL` mirror URL recorded in `Provenance`.
pub const GNUCOBOL_UPSTREAM_REPO: &str = "https://github.com/OCamlPro/gnucobol";

/// Pinned `GnuCOBOL` Git commit SHA-1 recorded in `Provenance`.
pub const GNUCOBOL_PINNED_COMMIT: &str = "02294c68b67eef1e407f3567b50173593dd160af";

/// Imported `GnuCOBOL` bundles keyed by `.at` stem (plus `"standalone_cob"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GnuCobolImportResult {
    /// Map from suite file stem (e.g., `"syn_move"`, `"run_fundamental"`) to its [`TestManifest`] list.
    pub by_file: BTreeMap<String, Vec<TestManifest>>,
    /// Total number of `AT_SETUP` groups + standalone `.cob` programs imported.
    pub total_tests: usize,
}

/// Top-level M4 macro invocation parsed from an Autotest `.at` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M4MacroCall {
    /// Macro identifier (e.g., `"AT_SETUP"`, `"AT_DATA"`, `"AT_CHECK"`).
    pub name: String,
    /// Unquoted and quadrigraph-decoded positional arguments.
    pub args: Vec<String>,
    /// One-based starting line number in the `.at` file.
    pub line: u32,
}

/// Quoting style observed while scanning a single M4 macro argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum M4ArgQuoting {
    /// Unquoted argument text requiring trim and quadrigraph decoding.
    Unbracketed,
    /// Argument contained `[...]` M4 quoting preserving verbatim whitespace.
    Bracketed,
}

/// Mutable builder state for an active `AT_SETUP ... AT_CLEANUP` group.
struct SetupGroupBuilder<'a> {
    /// 1-based ordinal within the `.at` file.
    ordinal: usize,
    /// Title argument from `AT_SETUP([title])`.
    title: String,
    /// Starting line in `.at` file.
    line: u32,
    /// Initial files created before any `AT_CHECK`.
    files: Vec<WorkspaceFile>,
    /// Set of filenames currently materialized in the sandbox.
    known_files: BTreeSet<String>,
    /// Map of `expout`/`experr` contents written via `AT_DATA`.
    named_outputs: BTreeMap<String, String>,
    /// Persistent `export KEY=VAL` bindings active across subsequent commands in this group.
    exported_env: Vec<(String, String)>,
    /// Ordered execution steps.
    steps: Vec<TestStep>,
    /// Required capabilities inferred from `AT_SKIP_IF` / manual screen macros.
    capabilities: BTreeSet<Capability>,
    /// Optional `XFAIL` reason.
    xfail_reason: Option<String>,
    /// Optional `SKIP` reason.
    skip_reason: Option<String>,
    /// Accumulated COBOL source text for taxonomy tagging.
    cobol_text_upper: String,
    /// Sibling `.cob` templates available for `${TEMPLATE}/...` `sed` substitutions.
    templates: &'a BTreeMap<String, String>,
}

/// Clean-room FCD3 copybook materialized for `gnucobol/standalone/tutorial`.
const STANDALONE_XFHFCD3_CPY: &str = "       02  FCD-FILE-STATUS.
           04  FCD-STATUS-KEY-1        PIC X.
           04  FCD-STATUS-KEY-2        PIC X.
       02  FCD-BINARY                  REDEFINES FCD-FILE-STATUS
                                       PIC 9(4) COMP-X.
       02  FCD-LENGTH                  PIC 9(4) COMP-X.
       02  FCD-VERSION                 PIC 9(2) COMP-X.
           78  FCD--VERSION-NUMBER     VALUE 1.
       02  FCD-ORGANIZATION            PIC 9(2) COMP-X.
           78  FCD--LINE-SEQUENTIAL-ORG VALUE 0.
           78  FCD--SEQUENTIAL-ORG     VALUE 1.
           78  FCD--INDEXED-ORG        VALUE 2.
           78  FCD--DETERMINE-ORG      VALUE 255.
       02  FCD-ACCESS-MODE             PIC 9(2) COMP-X.
           78  FCD--DYNAMIC-ACCESS     VALUE 8.
       02  FCD-OPEN-MODE               PIC 9(2) COMP-X.
           78  FCD--OPEN-CLOSED        VALUE 128.
       02  FCD-RECORDING-MODE          PIC 9(2) COMP-X.
           78  FCD--RECMODE-FIXED      VALUE 0.
           78  FCD--RECMODE-VARIABLE   VALUE 1.
       02  FCD-FILE-FORMAT             PIC 9(2) COMP-X.
           78  FCD--FORMAT-COBOL2      VALUE 2.
           78  FCD--FORMAT-BIG         VALUE 4.
       02  FCD-LOCK-MODE               PIC 9(2) COMP-X.
           78  FCD--EXCLUSIVE-BIT      VALUE 1.
           78  FCD--ALLOW-READERS      VALUE 2.
           78  FCD--AUTO-LOCK-BIT      VALUE 4.
       02  FCD-STATUS-TYPE             PIC 9(2) COMP-X.
           78  FCD--STATUS-DEFINED     VALUE 128.
       02  FCD-OTHER-FLAGS             PIC 9(2) COMP-X.
           78  FCD--EXTERNAL-NAME      VALUE 64.
       02  FCD-FLAGS                   PIC 9(2) COMP-X.
           78  FCD--CR-DELIMITER       VALUE 1.
       02  FCD-LOCKTYPES               PIC 9(2) COMP-X.
       02  FCD-NAME-LENGTH             PIC 9(4) COMP-X.
       02  FCD-MAX-REC-LENGTH          PIC 9(9) COMP-X.
       02  FCD-MIN-REC-LENGTH          PIC 9(9) COMP-X.
       02  FCD-CURRENT-REC-LEN         PIC 9(9) COMP-X.
       02  FCD-LINE-COUNT              PIC 9(4) COMP-X.
       02  FCD-HANDLE                  USAGE POINTER.
       02  FCD-RECORD-ADDRESS          USAGE POINTER.
       02  FCD-FILENAME-ADDRESS        USAGE POINTER.
       02  FCD-IDXNAME-ADDRESS         USAGE POINTER.
       02  FCD-KEY-DEF-ADDRESS         USAGE POINTER.
";
