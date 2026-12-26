//! `COPY ... IN/OF ... REPLACING` copybook resolver and recursive token-stream expander.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, ResourceLimitKind, Result, SourceSpan};
use coblang_diag::{
    CopyFoldMode, Diagnostic, DiagnosticCode, DiagnosticSink, ExpansionKind,
    PartialReplaceLiteralMode, SourceMap,
};

use crate::cdf::{self, CdfEnv};
use crate::format::normalize_text;
use crate::pseudo_text::{
    PpToken, PpTokenKind, ReplacementRule, apply_replacement_rules,
    parse_replacing_clauses_checked, tokenize_normalized_lines,
};
use crate::{PreprocessConfig, PreprocessLimits};

/// Double-quote character (`0x22`).
const DQ: char = '"';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';

/// Default copybook file extensions probed in standard `GnuCOBOL` / `gcobol` search order.
const DEFAULT_COPY_EXTS: &[&str] = &[
    "", ".cpy", ".CPY", ".inc", ".INC", ".cbl", ".CBL", ".cob", ".COB",
];

/// Pluggable lookup interface resolving `COPY <name> [IN/OF <library>]` to `(path, text)`.
pub trait CopybookResolver: std::fmt::Debug {
    /// Resolves a copybook by name and optional library qualifier relative to `caller_dir`.
    ///
    /// # Arguments
    ///
    /// * `name` - Unquoted copybook name.
    /// * `library` - Optional unquoted `IN` / `OF` library qualifier.
    /// * `caller_dir` - Directory containing the file that issued the `COPY` statement.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::PreprocessError`] if no matching copybook file exists.
    fn resolve_copybook(
        &self,
        name: &str,
        library: Option<&str>,
        caller_dir: &Path,
    ) -> Result<(PathBuf, String)>;
}

/// Production filesystem [`CopybookResolver`] honoring `-I`, `COB_COPY_DIR`, `COB_COPY_LIB_*`, and `-ext`.
#[derive(Debug, Clone, Default)]
pub struct FilesystemCopybookResolver {
    /// Explicit `-I` search directories.
    pub include_dirs: Vec<PathBuf>,
    /// Additional copybook extensions (`-copyext` / `-ext`).
    pub extra_extensions: Vec<String>,
    /// Optional `COB_COPY_DIR` colon-separated path list.
    pub cob_copy_dir: Option<String>,
    /// Optional `COB_COPY_LIB_<UPPER_LIB>` directory overrides.
    pub library_dirs: BTreeMap<String, PathBuf>,
}

impl CopybookResolver for FilesystemCopybookResolver {
    /// Resolves `name` (and optional `library`) on disk across configured copybook directories.
    ///
    /// # Arguments
    ///
    /// * `name` - Copybook name token.
    /// * `library` - Optional library name token (`IN` / `OF`).
    /// * `caller_dir` - Directory containing the including file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::PreprocessError`] if no matching copybook file is found or readable.
    fn resolve_copybook(
        &self,
        name: &str,
        library: Option<&str>,
        caller_dir: &Path,
    ) -> Result<(PathBuf, String)> {
        let mut bases = Vec::new();
        let effective_lib = library.and_then(|lib| {
            let clean = unquote(lib);
            if self
                .library_dirs
                .get(&clean.to_ascii_uppercase())
                .is_some_and(|p| p.as_os_str().is_empty())
            {
                None
            } else {
                Some(clean)
            }
        });
        if let Some(clean_lib) = effective_lib {
            if let Some(mapped) = self.library_dirs.get(&clean_lib.to_ascii_uppercase()) {
                bases.push(mapped.clone());
            }
            bases.push(caller_dir.join(clean_lib));
            for inc in &self.include_dirs {
                bases.push(inc.join(clean_lib));
            }
            push_cob_copy_dir_bases(
                self.cob_copy_dir.as_deref(),
                caller_dir,
                Some(clean_lib),
                &mut bases,
            );
        } else {
            bases.push(caller_dir.to_path_buf());
            bases.extend(self.include_dirs.iter().cloned());
            push_cob_copy_dir_bases(self.cob_copy_dir.as_deref(), caller_dir, None, &mut bases);
        }

        let clean_name = unquote(name);
        for base in &bases {
            for ext in self.candidate_extensions() {
                let raw_candidate = if ext.is_empty() {
                    base.join(clean_name)
                } else if let Some(stripped) = ext.strip_prefix('.') {
                    base.join(format!("{clean_name}.{stripped}"))
                } else {
                    base.join(format!("{clean_name}.{ext}"))
                };
                let candidate = normalize_lexical_dotdot(&raw_candidate);
                if candidate_matches_on_disk(&candidate, !ext.is_empty()) {
                    let content = std::fs::read_to_string(&candidate)?;
                    return Ok((candidate, content));
                }
            }
        }

        if effective_lib.is_none()
            && let Some((logical_path, text)) = lookup_builtin_copybook(clean_name)
        {
            return Ok((PathBuf::from(logical_path), String::from(text)));
        }

        Err(CoblangError::PreprocessError {
            file: PathBuf::from(clean_name),
            line: coblang_common::LineNumber::ONE,
            column: coblang_common::ColumnNumber::ONE,
            message: format!("copybook `{clean_name}`: No such file or directory"),
        })
    }
}

/// Checks whether `candidate` is an existing regular file, enforcing exact directory-entry
/// filename casing on case-insensitive filesystems when `require_exact_case` is `true`.
///
/// # Arguments
///
/// * `candidate` - Candidate copybook filesystem path.
/// * `require_exact_case` - `true` for extension-probed candidates (`.cpy` vs `.CPY`).
#[must_use]
fn candidate_matches_on_disk(candidate: &Path, require_exact_case: bool) -> bool {
    if !candidate.is_file() {
        return false;
    }
    if !require_exact_case {
        return true;
    }
    has_exact_filename_case(candidate)
}

/// Checks that `candidate.file_name()` matches the exact casing of the directory entry on disk.
///
/// # Arguments
///
/// * `candidate` - Candidate file path whose basename is checked against its parent directory.
#[must_use]
fn has_exact_filename_case(candidate: &Path) -> bool {
    let parent = candidate
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    candidate.file_name().is_some_and(|target_name| {
        std::fs::read_dir(parent).map_or(true, |entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name() == target_name)
        })
    })
}

/// Normalizes lexical `..` (`ParentDir`) segments so `SUB/OSUB/../sub.inc` resolves even when `SUB/OSUB` is absent.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
fn normalize_lexical_dotdot(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut parts: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    let _ignored = parts.pop();
                } else {
                    parts.push(comp);
                }
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        PathBuf::from(".")
    } else {
        parts.iter().collect()
    }
}

/// Resolves clean-room built-in runtime interface copybooks (`gcwindow`, `screenio`).
///
/// # Arguments
///
/// * `clean_name` - Unquoted copybook basename or stem.
#[must_use]
fn lookup_builtin_copybook(clean_name: &str) -> Option<(&'static str, &'static str)> {
    let stem = clean_name
        .strip_suffix(".cpy")
        .or_else(|| clean_name.strip_suffix(".CPY"))
        .unwrap_or(clean_name);
    if stem.eq_ignore_ascii_case("gcwindow") {
        Some(("<builtin:gcwindow.cpy>", BUILTIN_GCWINDOW_CPY))
    } else if stem.eq_ignore_ascii_case("screenio") {
        Some(("<builtin:screenio.cpy>", BUILTIN_SCREENIO_CPY))
    } else {
        None
    }
}

/// Clean-room `gcwindow` TUI window parameter definitions for `CBL_GC_WINDOW`.
const BUILTIN_GCWINDOW_CPY: &str = "       01  WP-WINDOW-MODE              PIC X(02) VALUE '01'.
           88  WP-MODE-NEW             VALUE '01'.
           88  WP-MODE-DELETE          VALUE '02'.
           88  WP-MODE-HIDE            VALUE '03'.
           88  WP-MODE-SHOW            VALUE '04'.
           88  WP-MODE-TOP             VALUE '05'.
           88  WP-MODE-BOTTOM          VALUE '06'.
           88  WP-MODE-MOVE            VALUE '07'.
       01  WP-WINDOW-LIST              PIC X(02) VALUE '08'.
       01  WP-FLAG-VISIBLE             PIC S9(4) COMP-5 VALUE 0.
       01  WP-FLAG-HIDDEN              PIC S9(4) COMP-5 VALUE 1.
       01  WP-WINDOW-PARMS.
           05  WP-WINDOW-NUMBER        PIC S9(4) COMP-5 VALUE 0.
           05  WP-WINDOW-START-LINE    PIC S9(4) COMP-5 VALUE 1.
           05  WP-WINDOW-START-COL     PIC S9(4) COMP-5 VALUE 1.
           05  WP-WINDOW-LINES         PIC S9(4) COMP-5 VALUE 24.
           05  WP-WINDOW-COLUMNS       PIC S9(4) COMP-5 VALUE 80.
           05  WP-WINDOW-FG-COLOR      PIC S9(4) COMP-5 VALUE 7.
           05  WP-WINDOW-BG-COLOR      PIC S9(4) COMP-5 VALUE 0.
           05  WP-WINDOW-FLAGS         PIC S9(4) COMP-5 VALUE 0.
       01  WL-WINDOW-LIST.
           05  WL-WINDOW OCCURS 20 TIMES INDEXED BY WL-INDEX.
               10  WL-DEPTH                PIC S9(4) COMP-5.
               10  WL-WINDOW-NUMBER        PIC S9(4) COMP-5.
               10  WL-WINDOW-POSITION-LINE PIC S9(4) COMP-5.
               10  WL-WINDOW-POSITION-COL  PIC S9(4) COMP-5.
               10  WL-WINDOW-SIZE-LINES    PIC S9(4) COMP-5.
               10  WL-WINDOW-SIZE-COLS     PIC S9(4) COMP-5.
               10  WL-WINDOW-FG-COLOR      PIC S9(4) COMP-5.
               10  WL-WINDOW-BG-COLOR      PIC S9(4) COMP-5.
               10  WL-WINDOW-FLAGS         PIC S9(4) COMP-5.
";

/// Clean-room `screenio` CRT status and color constant definitions.
const BUILTIN_SCREENIO_CPY: &str = "       78  COB-SCR-OK                  VALUE 0000.
       78  COB-SCR-F1                  VALUE 1001.
       78  COB-SCR-F2                  VALUE 1002.
       78  COB-SCR-F3                  VALUE 1003.
       78  COB-SCR-F4                  VALUE 1004.
       78  COB-SCR-F5                  VALUE 1005.
       78  COB-SCR-F6                  VALUE 1006.
       78  COB-SCR-F7                  VALUE 1007.
       78  COB-SCR-F8                  VALUE 1008.
       78  COB-SCR-F9                  VALUE 1009.
       78  COB-SCR-F10                 VALUE 1010.
       78  COB-SCR-F11                 VALUE 1011.
       78  COB-SCR-F12                 VALUE 1012.
       78  COB-SCR-PAGE-UP             VALUE 2001.
       78  COB-SCR-PAGE-DOWN           VALUE 2002.
       78  COB-SCR-KEY-UP              VALUE 2003.
       78  COB-SCR-KEY-DOWN            VALUE 2004.
       78  COB-SCR-ESC                 VALUE 2005.
       78  COB-SCR-PRINT               VALUE 2006.
       78  COB-SCR-TAB                 VALUE 2007.
       78  COB-SCR-BACK-TAB            VALUE 2008.
       78  COB-SCR-KEY-LEFT            VALUE 2009.
       78  COB-SCR-KEY-RIGHT           VALUE 2010.
       78  COB-SCR-NO-FIELD            VALUE 8000.
       78  COB-SCR-TIME-OUT            VALUE 8001.
       78  COB-COLOR-BLACK             VALUE 0.
       78  COB-COLOR-BLUE              VALUE 1.
       78  COB-COLOR-GREEN             VALUE 2.
       78  COB-COLOR-CYAN              VALUE 3.
       78  COB-COLOR-RED               VALUE 4.
       78  COB-COLOR-MAGENTA           VALUE 5.
       78  COB-COLOR-YELLOW            VALUE 6.
       78  COB-COLOR-WHITE             VALUE 7.
";

impl FilesystemCopybookResolver {
    /// Builds the ordered extension probe list combining [`DEFAULT_COPY_EXTS`] and `extra_extensions`.
    #[must_use]
    fn candidate_extensions(&self) -> Vec<String> {
        let mut exts: Vec<String> = DEFAULT_COPY_EXTS
            .iter()
            .copied()
            .map(String::from)
            .collect();
        for extra in &self.extra_extensions {
            if !exts.contains(extra) {
                exts.push(extra.clone());
            }
        }
        exts
    }
}

/// Hermetic in-memory [`CopybookResolver`] used in unit tests.
#[derive(Debug, Clone, Default)]
pub struct InMemoryCopybookResolver {
    /// Map from `(optional_upper_lib, upper_name)` to `(display_path, content)`.
    files: BTreeMap<(Option<String>, String), (PathBuf, String)>,
}

impl InMemoryCopybookResolver {
    /// Creates an empty [`InMemoryCopybookResolver`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an in-memory copybook entry.
    ///
    /// # Arguments
    ///
    /// * `library` - Optional library name (`IN`/`OF`).
    /// * `name` - Copybook stem or filename.
    /// * `display_path` - Logical path reported in diagnostics.
    /// * `content` - Copybook COBOL source text.
    pub fn insert(&mut self, library: Option<&str>, name: &str, display_path: &str, content: &str) {
        self.files.insert(
            (
                library.map(|l| unquote(l).to_ascii_uppercase()),
                unquote(name).to_ascii_uppercase(),
            ),
            (PathBuf::from(display_path), String::from(content)),
        );
    }
}

impl CopybookResolver for InMemoryCopybookResolver {
    /// Looks up `(library, name)` inside the in-memory copybook map.
    ///
    /// # Arguments
    ///
    /// * `name` - Copybook name token.
    /// * `library` - Optional library qualifier.
    /// * `_caller_dir` - Unused caller directory.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::PreprocessError`] when `(library, name)` is absent from the map.
    fn resolve_copybook(
        &self,
        name: &str,
        library: Option<&str>,
        _caller_dir: &Path,
    ) -> Result<(PathBuf, String)> {
        let key = (
            library.map(|l| unquote(l).to_ascii_uppercase()),
            unquote(name).to_ascii_uppercase(),
        );
        self.files
            .get(&key)
            .cloned()
            .ok_or_else(|| CoblangError::PreprocessError {
                file: PathBuf::from(name),
                line: coblang_common::LineNumber::ONE,
                column: coblang_common::ColumnNumber::ONE,
                message: format!("copybook `{}`: No such file or directory", unquote(name)),
            })
    }
}

/// Mutable state threaded through recursive `COPY` expansion.
struct CopyExpandState<'a, 'b> {
    /// Preprocessor configuration.
    cfg: &'a PreprocessConfig<'a>,
    /// Root invocation directory for fallback copybook lookup (`SUB/SUB2/SUB3` -> `.`).
    invocation_cwd: &'a Path,
    /// Resource safeguard budgets.
    limits: PreprocessLimits,
    /// Cumulative expanded token count across the entire compilation unit.
    emitted_tokens: usize,
    /// Active CDF environment.
    cdf_env: &'b mut CdfEnv,
    /// Active source map.
    source_map: &'b mut SourceMap,
    /// Diagnostic sink.
    sink: &'b mut DiagnosticSink,
    /// Active inclusion stack for cycle detection.
    active_stack: &'b mut Vec<String>,
    /// Enclosing `COPY ... REPLACING` rule layers propagated once to nested copybooks.
    active_replacing_stack: Vec<Vec<ReplacementRule>>,
}

/// Recursively expands all `COPY` statements inside `tokens` under default [`PreprocessLimits`].
///
/// # Arguments
///
/// * `tokens` - Input [`PpToken`] stream.
/// * `caller_dir` - Directory of the file that owns `tokens`.
/// * `cfg` - Active [`PreprocessConfig`].
/// * `cdf_env` - Mutable [`CdfEnv`] shared across included copybooks.
/// * `source_map` - Mutable [`SourceMap`].
/// * `sink` - Mutable [`DiagnosticSink`].
/// * `active_stack` - Canonical path stack used to detect recursive `COPY` cycles.
///
/// # Errors
///
/// Propagates [`CoblangError`] if `SourceMap` or [`PreprocessLimits`] limits are exceeded.
pub fn expand_copy_tokens(
    tokens: &[PpToken],
    caller_dir: &Path,
    cfg: &PreprocessConfig<'_>,
    cdf_env: &mut CdfEnv,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
    active_stack: &mut Vec<String>,
) -> Result<Vec<PpToken>> {
    expand_copy_tokens_with_limits(
        tokens,
        caller_dir,
        (cfg, PreprocessLimits::default()),
        cdf_env,
        source_map,
        sink,
        active_stack,
    )
}

/// Recursively expands all `COPY` statements inside `tokens` under explicit [`PreprocessLimits`].
///
/// # Arguments
///
/// * `tokens` - Input [`PpToken`] stream.
/// * `caller_dir` - Directory of the file that owns `tokens`.
/// * `cfg_and_limits` - Active [`PreprocessConfig`] paired with explicit [`PreprocessLimits`] budgets.
/// * `cdf_env` - Mutable [`CdfEnv`] shared across included copybooks.
/// * `source_map` - Mutable [`SourceMap`].
/// * `sink` - Mutable [`DiagnosticSink`].
/// * `active_stack` - Canonical path stack used to detect recursive `COPY` cycles.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] if `COPY` depth or expanded token budgets trip.
pub fn expand_copy_tokens_with_limits(
    tokens: &[PpToken],
    caller_dir: &Path,
    cfg_and_limits: (&PreprocessConfig<'_>, PreprocessLimits),
    cdf_env: &mut CdfEnv,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
    active_stack: &mut Vec<String>,
) -> Result<Vec<PpToken>> {
    expand_copy_tokens_with_cwd(
        tokens,
        (caller_dir, caller_dir),
        cfg_and_limits,
        cdf_env,
        source_map,
        sink,
        active_stack,
    )
}

/// Recursively expands `COPY` statements tracking both `caller_dir` and root `invocation_cwd`.
///
/// # Arguments
///
/// * `tokens` - Input [`PpToken`] stream.
/// * `dirs` - `(caller_dir, invocation_cwd)` directory pair.
/// * `cfg_and_limits` - Active [`PreprocessConfig`] paired with [`PreprocessLimits`].
/// * `cdf_env` - Mutable [`CdfEnv`].
/// * `source_map` - Mutable [`SourceMap`].
/// * `sink` - Mutable [`DiagnosticSink`].
/// * `active_stack` - Canonical path stack used to detect recursive `COPY` cycles.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] if `COPY` depth or expanded token budgets trip.
pub(crate) fn expand_copy_tokens_with_cwd(
    tokens: &[PpToken],
    dirs: (&Path, &Path),
    cfg_and_limits: (&PreprocessConfig<'_>, PreprocessLimits),
    cdf_env: &mut CdfEnv,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
    active_stack: &mut Vec<String>,
) -> Result<Vec<PpToken>> {
    let (caller_dir, invocation_cwd) = dirs;
    let (cfg, limits) = cfg_and_limits;
    let mut state = CopyExpandState {
        cfg,
        invocation_cwd,
        limits,
        emitted_tokens: 0,
        cdf_env,
        source_map,
        sink,
        active_stack,
        active_replacing_stack: Vec::new(),
    };
    expand_copy_inner(tokens, caller_dir, &mut state)
}

/// Preprocessor library inclusion verb (`COPY` vs CODASYL `COBOL-60`..=`COBOL-65` `INCLUDE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InclusionVerb {
    /// Standard `COPY` statement (`COBOL-65` onward).
    Copy,
    /// Pre-`COPY` CODASYL `INCLUDE` statement (`COBOL-60`..=`COBOL-65`).
    Include,
}

impl InclusionVerb {
    /// Returns the uppercase keyword label for diagnostic prose.
    #[must_use]
    const fn label(self) -> &'static str {
        match self {
            Self::Copy => "COPY",
            Self::Include => "INCLUDE",
        }
    }
}

/// Returns `true` when CODASYL `INCLUDE library-name` preprocessing is active (`COBOL-60`..=`COBOL-65`).
///
/// # Arguments
///
/// * `dialect_cfg` - Active [`coblang_diag::DialectConfig`].
#[must_use]
const fn is_include_verb_enabled(dialect_cfg: &coblang_diag::DialectConfig) -> bool {
    matches!(
        dialect_cfg.base_dialect,
        coblang_common::Dialect::Cobol60
            | coblang_common::Dialect::Cobol61
            | coblang_common::Dialect::Cobol61Extended
            | coblang_common::Dialect::Cobol65
    )
}

/// Inner recursive `COPY` / `INCLUDE` loop operating on [`CopyExpandState`].
///
/// # Arguments
///
/// * `tokens` - Token slice to scan.
/// * `caller_dir` - Caller directory.
/// * `state` - Mutable expansion state.
///
/// # Errors
///
/// Returns [`CoblangError::ResourceLimitExceeded`] or `SourceMap` capacity errors when limits are exceeded.
fn expand_copy_inner(
    tokens: &[PpToken],
    caller_dir: &Path,
    state: &mut CopyExpandState<'_, '_>,
) -> Result<Vec<PpToken>> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut idx = 0_usize;
    let mut in_exec_block = false;
    let allow_include = is_include_verb_enabled(state.cfg.dialect_config);

    while let Some(tok) = tokens.get(idx) {
        if tok.kind == PpTokenKind::Word {
            if tok.text.eq_ignore_ascii_case("EXEC") || tok.text.eq_ignore_ascii_case("EXECUTE") {
                in_exec_block = true;
            } else if tok.text.eq_ignore_ascii_case("END-EXEC") {
                in_exec_block = false;
            }
        }
        let inc_verb = if !in_exec_block && tok.kind == PpTokenKind::Word {
            if tok.text.eq_ignore_ascii_case("COPY") {
                Some(InclusionVerb::Copy)
            } else if allow_include && tok.text.eq_ignore_ascii_case("INCLUDE") {
                Some(InclusionVerb::Include)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(verb) = inc_verb {
            let (next_idx, expanded) =
                expand_single_copy_stmt(tokens, idx, tok.span, verb, caller_dir, state)?;
            out.extend(expanded);
            idx = next_idx;
        } else {
            state.emitted_tokens = state.emitted_tokens.saturating_add(1);
            if state.emitted_tokens > state.limits.max_expanded_tokens {
                return Err(CoblangError::ResourceLimitExceeded {
                    resource: ResourceLimitKind::ExpandedTokens,
                    limit: state.limits.max_expanded_tokens,
                    observed: state.emitted_tokens,
                });
            }
            if tok.kind == PpTokenKind::Word
                && let Some(rep) = state.cdf_env.lookup_raw_token(&tok.text)
            {
                let rep_lines = [crate::format::NormalizedLine {
                    line_no: 1,
                    sequence: String::new(),
                    indicator: crate::format::LineIndicator::NormalSpace,
                    zone: tok.zone,
                    code: String::from(rep),
                    span: tok.span,
                    listing_control: None,
                }];
                let rep_toks = tokenize_normalized_lines(&rep_lines, state.sink);
                for (r_idx, mut rtok) in rep_toks.into_iter().enumerate() {
                    if r_idx == 0 {
                        rtok.spacing = tok.spacing;
                    }
                    rtok.zone = tok.zone;
                    rtok.span = tok.span;
                    out.push(rtok);
                }
            } else {
                out.push(tok.clone());
            }
            idx += 1;
        }
    }
    Ok(out)
}

/// Parsed header of a `COPY <name> [IN/OF <lib>] [SUPPRESS [PRINTING]] [REPLACING ...]` statement.
struct ParsedCopyStmt<'a> {
    /// Name token of the requested copybook.
    name_tok: &'a PpToken,
    /// Optional `IN` / `OF` library qualifier.
    library: Option<&'a str>,
    /// Compiled `REPLACING` rules.
    rules: Vec<ReplacementRule>,
}

/// Parses the body tokens of a `COPY` or `INCLUDE` statement (between the verb and `.`).
///
/// # Arguments
///
/// * `stmt_body` - Tokens inside the `COPY` / `INCLUDE` statement.
/// * `copy_span` - Span of the `COPY` / `INCLUDE` keyword.
/// * `verb` - Whether `COPY` or `INCLUDE` opened the statement.
/// * `lit_mode` - [`PartialReplaceLiteralMode`] governing literal partial replacements.
/// * `sink` - Diagnostic sink.
#[must_use]
fn parse_copy_header<'a>(
    stmt_body: &'a [PpToken],
    copy_span: SourceSpan,
    verb: InclusionVerb,
    lit_mode: PartialReplaceLiteralMode,
    sink: &mut DiagnosticSink,
) -> Option<ParsedCopyStmt<'a>> {
    let kw = verb.label();
    let Some(name_tok) = stmt_body.first() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(copy_span),
            format!("missing copybook name after `{kw}`"),
        ));
        return None;
    };

    let mut cursor = 1_usize;
    let mut library: Option<&str> = None;
    if let Some(in_kw) = stmt_body.get(cursor)
        && (in_kw.text.eq_ignore_ascii_case("IN") || in_kw.text.eq_ignore_ascii_case("OF"))
    {
        let Some(lib_tok) = stmt_body.get(cursor + 1) else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(in_kw.span),
                format!("missing library name after `IN`/`OF` in `{kw}`"),
            ));
            return None;
        };
        library = Some(lib_tok.text.as_str());
        cursor += 2;
    }

    if stmt_body
        .get(cursor)
        .is_some_and(|t| t.text.eq_ignore_ascii_case("SUPPRESS"))
    {
        cursor += 1;
        if stmt_body
            .get(cursor)
            .is_some_and(|t| t.text.eq_ignore_ascii_case("PRINTING"))
        {
            cursor += 1;
        }
    }

    let rules = if let Some(rep_kw) = stmt_body.get(cursor) {
        if rep_kw.text.eq_ignore_ascii_case("REPLACING") {
            let clause_slice = stmt_body.get(cursor + 1..).unwrap_or(&[]);
            let (parsed_rules, had_syntax_error) =
                parse_replacing_clauses_checked(clause_slice, rep_kw.span, lit_mode, sink);
            if had_syntax_error {
                return None;
            }
            parsed_rules
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(rep_kw.span),
                format!("unexpected token `{}` in `{kw}` statement", rep_kw.text),
            ));
            return None;
        }
    } else {
        Vec::new()
    };

    Some(ParsedCopyStmt {
        name_tok,
        library,
        rules,
    })
}

/// Emits [`DiagnosticCode::E0009DialectUnconformable`] when `"copy-statement"` is `Unconformable` (`COBOL-60`..=`COBOL-65`).
///
/// # Arguments
///
/// * `copy_span` - Span of the `COPY` keyword.
/// * `dialect_cfg` - Active [`coblang_diag::DialectConfig`].
/// * `sink` - Mutable [`DiagnosticSink`].
fn check_copy_era_conformance(
    copy_span: SourceSpan,
    dialect_cfg: &coblang_diag::DialectConfig,
    sink: &mut DiagnosticSink,
) {
    if dialect_cfg
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::CopyStatement)
        .copied()
        == Some(coblang_diag::FeatureDisposition::Unconformable)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(copy_span),
            format!(
                "COPY statement does not conform to {}",
                dialect_cfg.base_dialect.display_label()
            ),
        ));
    }
}

/// Parses and expands one `COPY` or `INCLUDE` statement (`name [OF/IN lib] [SUPPRESS [PRINTING]] [REPLACING ...].`).
///
/// # Arguments
///
/// * `tokens` - Full token slice.
/// * `copy_idx` - Index of the `COPY` or `INCLUDE` keyword.
/// * `copy_span` - Span of the `COPY` or `INCLUDE` keyword.
/// * `verb` - Whether `COPY` or `INCLUDE` opened the statement.
/// * `caller_dir` - Caller directory for relative lookup.
/// * `state` - Mutable expansion state.
///
/// # Errors
///
/// Propagates [`CoblangError`] if nested `COPY` depth, token budgets, or `SourceMap` limits are exceeded.
fn expand_single_copy_stmt(
    tokens: &[PpToken],
    copy_idx: usize,
    copy_span: SourceSpan,
    verb: InclusionVerb,
    caller_dir: &Path,
    state: &mut CopyExpandState<'_, '_>,
) -> Result<(usize, Vec<PpToken>)> {
    if verb == InclusionVerb::Copy {
        check_copy_era_conformance(copy_span, state.cfg.dialect_config, state.sink);
    }
    let kw = verb.label();
    let mut end_idx = copy_idx + 1;
    let mut in_pseudo = false;
    while let Some(t) = tokens.get(end_idx) {
        if t.kind == PpTokenKind::PseudoDelimiter {
            in_pseudo = !in_pseudo;
        } else if t.kind == PpTokenKind::Period && !in_pseudo {
            break;
        }
        end_idx += 1;
    }
    if tokens.get(end_idx).is_none() {
        state.sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(copy_span),
            format!("unterminated `{kw}` statement (missing `.`)"),
        ));
        return Ok((tokens.len(), Vec::new()));
    }

    let stmt_body = tokens.get(copy_idx + 1..end_idx).unwrap_or(&[]);
    let Some(hdr) = parse_copy_header(
        stmt_body,
        copy_span,
        verb,
        state.cfg.dialect_config.partial_replace_literal_src,
        state.sink,
    ) else {
        return Ok((end_idx + 1, Vec::new()));
    };

    let Some((resolved_path, copy_text)) =
        resolve_copybook_with_lib_fallback(&hdr, copy_span, caller_dir, state)
    else {
        return Ok((end_idx + 1, Vec::new()));
    };

    let display_key = resolved_path.to_string_lossy().to_string();
    let canonical_key = std::fs::canonicalize(&resolved_path)
        .map_or_else(|_| display_key.clone(), |p| p.to_string_lossy().to_string());
    if state.active_stack.contains(&canonical_key) {
        let cyc_fid = state.source_map.add_file(display_key.clone(), copy_text)?;
        let cyc_span = SourceSpan::new(
            cyc_fid,
            coblang_common::ByteOffset::ZERO,
            coblang_common::ByteLength::ZERO,
            copy_span.expansion_id,
        );
        state.sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            Some(cyc_span),
            format!("recursive inclusion: `{kw}` of `{display_key}`"),
        ));
        return Ok((end_idx + 1, Vec::new()));
    }
    if state.active_stack.len() > state.limits.max_copy_depth {
        return Err(CoblangError::ResourceLimitExceeded {
            resource: ResourceLimitKind::CopyDepth,
            limit: state.limits.max_copy_depth,
            observed: state.active_stack.len(),
        });
    }

    let exp_id = state.source_map.record_expansion(
        copy_span.expansion_id,
        copy_span,
        ExpansionKind::Copybook,
    )?;
    let cpy_file_id = state.source_map.add_file(display_key, copy_text.clone())?;
    let cpy_lines = normalize_text(
        cpy_file_id,
        &copy_text,
        state.cfg.initial_format,
        state.cfg.dialect_config,
        state.cfg.debug_policy,
        exp_id,
        state.sink,
    );
    let cpy_cdf = cdf::process_cdf_lines(&cpy_lines, state.cdf_env, state.sink);
    let cpy_tokens = crate::pseudo_text::tokenize_normalized_lines_for_dialect(
        &cpy_cdf,
        state.cfg.dialect_config,
        state.sink,
    );
    let mut replaced = apply_rules_preserving_nested_replacing(&cpy_tokens, &hdr.rules);
    for outer_rules in state.active_replacing_stack.iter().rev() {
        replaced = apply_rules_preserving_nested_replacing(&replaced, outer_rules);
    }

    let child_dir = resolved_path.parent().unwrap_or(caller_dir);
    state.active_stack.push(canonical_key);
    let pushed_rules = !hdr.rules.is_empty();
    if pushed_rules {
        state.active_replacing_stack.push(hdr.rules);
    }
    let nested_expanded_res = expand_copy_inner(&replaced, child_dir, state);
    if pushed_rules {
        let _ignored = state.active_replacing_stack.pop();
    }
    state.active_stack.pop();

    Ok((end_idx + 1, nested_expanded_res?))
}

/// Applies `rules` across `tokens` while shielding `REPLACING ... .` clauses of nested `COPY` statements.
///
/// # Arguments
///
/// * `tokens` - Copybook token slice.
/// * `rules` - Replacement rules to apply.
#[must_use]
fn apply_rules_preserving_nested_replacing(
    tokens: &[PpToken],
    rules: &[ReplacementRule],
) -> Vec<PpToken> {
    if rules.is_empty() {
        return tokens.to_vec();
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut chunk_start = 0_usize;
    let mut idx = 0_usize;

    while let Some(tok) = tokens.get(idx) {
        if tok.kind == PpTokenKind::Word && tok.text.eq_ignore_ascii_case("COPY") {
            let mut scan = idx + 1;
            let mut in_pseudo = false;
            let mut rep_start: Option<usize> = None;
            while let Some(inner) = tokens.get(scan) {
                if inner.kind == PpTokenKind::PseudoDelimiter {
                    in_pseudo = !in_pseudo;
                } else if !in_pseudo && inner.kind == PpTokenKind::Period {
                    break;
                } else if !in_pseudo
                    && rep_start.is_none()
                    && inner.text.eq_ignore_ascii_case("REPLACING")
                {
                    rep_start = Some(scan);
                }
                scan += 1;
            }
            if let Some(rs) = rep_start
                && tokens.get(scan).is_some()
            {
                let before_rep = tokens.get(chunk_start..rs).unwrap_or(&[]);
                out.extend(apply_replacement_rules(before_rep, rules));
                out.extend_from_slice(tokens.get(rs..=scan).unwrap_or(&[]));
                idx = scan + 1;
                chunk_start = idx;
                continue;
            }
        }
        idx += 1;
    }
    if chunk_start < tokens.len() {
        let tail = tokens.get(chunk_start..).unwrap_or(&[]);
        out.extend(apply_replacement_rules(tail, rules));
    }
    out
}

/// Splits `COB_COPY_DIR` on `;` and non-drive-letter `:`, preserving empty segments (`caller_dir`).
///
/// # Arguments
///
/// * `raw` - Non-empty raw `COB_COPY_DIR` string.
#[must_use]
pub fn split_cob_copy_dir_segments(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        let is_drive_colon = ch == ':'
            && cur.len() == 1
            && cur.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && chars
                .peek()
                .is_some_and(|&next_ch| next_ch == '/' || next_ch == '\\');
        if ch == ';' || (ch == ':' && !is_drive_colon) {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

/// Appends `COB_COPY_DIR` entries onto `bases`, treating empty `:` / `;` segments as `caller_dir`.
///
/// # Arguments
///
/// * `cob_copy_dir` - Optional raw `COB_COPY_DIR` value.
/// * `caller_dir` - Directory used to anchor empty or relative `COB_COPY_DIR` entries.
/// * `lib` - Optional `IN` / `OF` library subdirectory.
/// * `bases` - Output search path vector.
fn push_cob_copy_dir_bases(
    cob_copy_dir: Option<&str>,
    caller_dir: &Path,
    lib: Option<&str>,
    bases: &mut Vec<PathBuf>,
) {
    let Some(env_dirs) = cob_copy_dir else {
        return;
    };
    if env_dirs.is_empty() {
        return;
    }
    for entry in split_cob_copy_dir_segments(env_dirs) {
        let root = if entry.is_empty() {
            caller_dir.to_path_buf()
        } else {
            let p = Path::new(&entry);
            if p.is_relative() {
                caller_dir.join(p)
            } else {
                p.to_path_buf()
            }
        };
        match lib {
            Some(clean_lib) => bases.push(root.join(clean_lib)),
            None => bases.push(root),
        }
    }
}

/// Resolves a copybook via [`CopybookResolver`], falling back to unqualified lookup with a warning
/// when an explicit `IN`/`OF` library cannot be found under `GnuCOBOL` dialect rules.
///
/// # Arguments
///
/// * `hdr` - Parsed `COPY` statement header.
/// * `copy_span` - Span of the `COPY` keyword.
/// * `caller_dir` - Caller directory for relative lookup.
/// * `state` - Mutable expansion state.
fn resolve_copybook_with_lib_fallback(
    hdr: &ParsedCopyStmt<'_>,
    copy_span: SourceSpan,
    caller_dir: &Path,
    state: &mut CopyExpandState<'_, '_>,
) -> Option<(PathBuf, String)> {
    let fold = state.cfg.dialect_config.fold_copy;
    let raw_name = &hdr.name_tok.text;
    match try_resolve_across_dirs_and_fold(raw_name, hdr.library, fold, caller_dir, state) {
        Ok(pair) => Some(pair),
        Err(err) => {
            if let Some(lib_raw) = hdr.library
                && matches!(
                    state.cfg.dialect_config.base_dialect,
                    coblang_common::Dialect::Gnu | coblang_common::Dialect::Default
                )
                && let Ok(pair) =
                    try_resolve_across_dirs_and_fold(raw_name, None, fold, caller_dir, state)
            {
                state.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Obsolete,
                    Some(copy_span),
                    format!(
                        "copybook not found in library '{}', library-name ignored",
                        unquote(lib_raw)
                    ),
                ));
                return Some(pair);
            }
            state.sink.emit(Diagnostic::error(
                DiagnosticCode::E0001Preprocessor,
                Some(hdr.name_tok.span),
                err.to_string(),
            ));
            None
        }
    }
}

/// Probes `copybook_resolver` across primary/folded names and `(caller_dir, invocation_cwd)`.
///
/// # Arguments
///
/// * `raw_name` - Raw copybook token text.
/// * `library` - Optional library qualifier.
/// * `fold` - Active [`CopyFoldMode`].
/// * `caller_dir` - Directory of the file containing `COPY`.
/// * `state` - Active [`CopyExpandState`].
///
/// # Errors
///
/// Returns [`CoblangError::PreprocessError`] when neither folded nor raw copybook candidates resolve.
fn try_resolve_across_dirs_and_fold(
    raw_name: &str,
    library: Option<&str>,
    fold: CopyFoldMode,
    caller_dir: &Path,
    state: &CopyExpandState<'_, '_>,
) -> Result<(PathBuf, String)> {
    let clean = unquote(raw_name);
    let primary = match fold {
        CopyFoldMode::Lower => clean.to_ascii_lowercase(),
        CopyFoldMode::Upper => clean.to_ascii_uppercase(),
        CopyFoldMode::Preserve => String::from(clean),
    };
    match resolve_in_caller_or_cwd(&primary, library, caller_dir, state) {
        Ok(found) => Ok(found),
        Err(first_err) => {
            if primary != clean
                && let Ok(found) = resolve_in_caller_or_cwd(clean, library, caller_dir, state)
            {
                return Ok(found);
            }
            Err(first_err)
        }
    }
}

/// Resolves `candidate_name` in `caller_dir`, falling back to `state.invocation_cwd` if distinct.
///
/// # Arguments
///
/// * `candidate_name` - Unquoted copybook name candidate.
/// * `library` - Optional library qualifier.
/// * `caller_dir` - Immediate caller directory.
/// * `state` - Active [`CopyExpandState`].
///
/// # Errors
///
/// Propagates [`CoblangError`] from `copybook_resolver` when lookup fails in both directories.
fn resolve_in_caller_or_cwd(
    candidate_name: &str,
    library: Option<&str>,
    caller_dir: &Path,
    state: &CopyExpandState<'_, '_>,
) -> Result<(PathBuf, String)> {
    match state
        .cfg
        .copybook_resolver
        .resolve_copybook(candidate_name, library, caller_dir)
    {
        Ok(found) => Ok(found),
        Err(err) => {
            if state.invocation_cwd != caller_dir
                && let Ok(found) = state.cfg.copybook_resolver.resolve_copybook(
                    candidate_name,
                    library,
                    state.invocation_cwd,
                )
            {
                return Ok(found);
            }
            Err(err)
        }
    }
}

/// Strips optional surrounding single or double quotes from a copybook or library token.
///
/// # Arguments
///
/// * `raw` - Raw token text.
#[must_use]
fn unquote(raw: &str) -> &str {
    raw.trim_matches(DQ).trim_matches(SQ)
}
