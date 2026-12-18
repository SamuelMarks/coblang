//! COBOL reference-format scanner, `COPY`/`REPLACE` text manipulation, CDF directives, and source listings.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{ExpansionId, FileId, Result, SourceFormat, SourceSpan};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap};

/// Compiler Directing Facility (`>>DEFINE`, `>>IF`, `>>EVALUATE`, `>>TURN`, `*CBL`) processor.
pub mod cdf;
/// `COPY ... IN/OF ... REPLACING` resolver and recursive expander.
pub mod copy;
/// Provenance-preserving `EXEC SQL ... END-EXEC` and `EXEC CICS ... END-EXEC`
///
/// lowerer.
pub mod exec_block;
/// Fixed, Free, and Auto reference-format line normalizer and continuation joiner.
pub mod format;
/// `-E` preprocessed source emitter and `-t` / `-T` formatted compiler listing generator.
pub mod listing;
/// Preprocessor text-word tokenizer and `==...==` pseudo-text replacement engine.
pub mod pseudo_text;
/// Phase-2 `REPLACE` / `REPLACE ALSO` / `REPLACE OFF` statement engine.
pub mod replace;

pub use cdf::{
    CdfEnv, CdfValue, DpcInDataRecord, LeapSecondMode, PropagateMode, TurnCheckingState,
    TurnDirectiveRecord,
};
pub use copy::{
    CopybookResolver, FilesystemCopybookResolver, InMemoryCopybookResolver,
    split_cob_copy_dir_segments,
};
pub use exec_block::{
    ExecCicsBackend, ExecPreprocessConfig, ExecSqlBackend, NoExternalSqlPreprocessor,
    SqlHostBinding, SqlPreprocessorPort, extract_sql_query_and_host_bindings,
    lower_exec_blocks_in_tokens,
};
pub use format::{
    DebugLinePolicy, LineIndicator, ListingControl, MarginZone, NormalizedLine, normalize_file,
};
pub use listing::{
    HeaderVisibility, ListingOptions, ListingSymbols, ListingWidth, MIN_LISTING_LINES_PER_PAGE,
    MessageVisibility, emit_preprocessed_source, render_compiler_listing,
    render_compiler_listing_with_sources, validate_listing_options,
};
pub use pseudo_text::{
    PpToken, PpTokenKind, ReplacementPatternKind, ReplacementRule, SpacingHint,
    apply_replacement_rules, parse_replacing_clauses, tokenize_normalized_lines,
    tokenize_normalized_lines_for_dialect,
};
pub use replace::{
    apply_replace_statements, apply_replace_statements_with_limit,
    apply_replace_statements_with_mode, check_replace_era_conformance,
};

/// Deterministic resource ceilings protecting the preprocessor against recursive or exponential bombs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreprocessLimits {
    /// Maximum nested `COPY` inclusion depth (`64` by default).
    pub max_copy_depth: usize,
    /// Maximum expanded [`PpToken`] count produced by `COPY` or `REPLACE` (`500_000` by default).
    pub max_expanded_tokens: usize,
}

impl Default for PreprocessLimits {
    /// Returns production preprocessor safeguard ceilings (`64` depth, `500_000` tokens).
    fn default() -> Self {
        Self::new(64, 500_000)
    }
}

impl PreprocessLimits {
    /// Constructs explicit [`PreprocessLimits`].
    ///
    /// # Arguments
    ///
    /// * `max_copy_depth` - Maximum nested `COPY` depth.
    /// * `max_expanded_tokens` - Maximum total expanded token count.
    #[must_use]
    pub const fn new(max_copy_depth: usize, max_expanded_tokens: usize) -> Self {
        Self {
            max_copy_depth,
            max_expanded_tokens,
        }
    }
}

/// Borrowed root source file metadata and decoded UTF-8 text passed to the preprocessor.
#[derive(Debug, Clone, Copy)]
pub struct PreprocessSourceInput<'a> {
    /// Display path of the root source file.
    pub path: &'a str,
    /// Directory containing the root source file for relative `COPY` lookup.
    pub caller_dir: &'a Path,
    /// Decoded UTF-8 source text.
    pub source_text: &'a str,
}

impl<'a> PreprocessSourceInput<'a> {
    /// Constructs a [`PreprocessSourceInput`] from a display `path`, `caller_dir`, and `source_text`.
    ///
    /// # Arguments
    ///
    /// * `path` - Display path of the root source file.
    /// * `caller_dir` - Directory containing the root source file for relative `COPY` lookup.
    /// * `source_text` - Decoded UTF-8 source text.
    #[must_use]
    pub const fn new(path: &'a str, caller_dir: &'a Path, source_text: &'a str) -> Self {
        Self {
            path,
            caller_dir,
            source_text,
        }
    }
}

/// Complete configuration for running the multi-phase COBOL preprocessor on a root file.
#[derive(Debug)]
pub struct PreprocessConfig<'a> {
    /// Initial source reference format (`Fixed`, `Free`, or `Auto`).
    pub initial_format: SourceFormat,
    /// Active dialect configuration profile.
    pub dialect_config: &'a DialectConfig,
    /// Policy governing column-7 `'D'` debugging lines.
    pub debug_policy: DebugLinePolicy,
    /// Pre-populated CDF variable definitions (`-Dname=val`).
    pub initial_defines: &'a [(String, CdfValue)],
    /// Copybook lookup implementation.
    pub copybook_resolver: &'a dyn CopybookResolver,
}

/// Output produced by [`preprocess_source_file`] across all preprocessor phases.
#[derive(Debug, Clone)]
pub struct PreprocessedUnit {
    /// Root [`FileId`] inside `source_map`.
    pub root_file_id: FileId,
    /// End-of-file byte offset of `source_text` inside `root_file_id`.
    pub root_eof_offset: coblang_common::ByteOffset,
    /// Normalized lines of the root source file (used for `-t` / `-T` source listings).
    pub root_lines: Vec<NormalizedLine>,
    /// Active post-CDF normalized lines of the root source file (used for `$SET` / `>>COBOL-WORDS` scanning).
    pub active_lines: Vec<NormalizedLine>,
    /// Final expanded token stream after CDF, `COPY`, and `REPLACE` processing.
    pub tokens: Vec<PpToken>,
    /// Final CDF environment state (including `>>TURN` directives).
    pub cdf_env: CdfEnv,
}

/// Runs reference-format normalization, CDF filtering, `COPY` expansion, and `REPLACE` on `source_text`.
///
/// # Arguments
///
/// * `path` - Display path of the root source file.
/// * `caller_dir` - Directory containing the root source file for relative `COPY` lookup.
/// * `source_text` - Decoded UTF-8 source text.
/// * `cfg` - Preprocessor configuration and copybook resolver.
/// * `source_map` - Mutable [`SourceMap`] recording files and expansion frames.
/// * `sink` - Mutable [`DiagnosticSink`] collecting preprocessor errors and warnings.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `SourceMap` or [`PreprocessLimits`] capacity is exceeded.
pub fn preprocess_source_file(
    path: &str,
    caller_dir: &Path,
    source_text: &str,
    cfg: &PreprocessConfig<'_>,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<PreprocessedUnit> {
    preprocess_source_file_with_limits(
        path,
        caller_dir,
        source_text,
        cfg,
        PreprocessLimits::default(),
        source_map,
        sink,
    )
}

/// Runs all preprocessor phases under explicit [`PreprocessLimits`] budgets.
///
/// # Arguments
///
/// * `path` - Display path of the root source file.
/// * `caller_dir` - Directory containing the root source file for relative `COPY` lookup.
/// * `source_text` - Decoded UTF-8 source text.
/// * `cfg` - Preprocessor configuration and copybook resolver.
/// * `limits` - Explicit [`PreprocessLimits`] budgets.
/// * `source_map` - Mutable [`SourceMap`] recording files and expansion frames.
/// * `sink` - Mutable [`DiagnosticSink`] collecting preprocessor errors and warnings.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::ResourceLimitExceeded`] if `COPY` depth or expanded
/// token budgets are exceeded, or propagates `SourceMap` capacity errors.
pub fn preprocess_source_file_with_limits(
    path: &str,
    caller_dir: &Path,
    source_text: &str,
    cfg: &PreprocessConfig<'_>,
    limits: PreprocessLimits,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<PreprocessedUnit> {
    preprocess_source_file_with_env(
        PreprocessSourceInput::new(path, caller_dir, source_text),
        cfg,
        &[],
        limits,
        source_map,
        sink,
    )
}

/// Runs all preprocessor phases under explicit [`PreprocessLimits`] and ambient `(KEY, VALUE)` environment pairs.
///
/// # Arguments
///
/// * `source` - Root [`PreprocessSourceInput`] containing display path, caller directory, and UTF-8 text.
/// * `cfg` - Preprocessor configuration and copybook resolver.
/// * `env_vars` - Ambient `(KEY, VALUE)` environment variables visible to `>>DEFINE ... AS PARAMETER`.
/// * `limits` - Explicit [`PreprocessLimits`] budgets.
/// * `source_map` - Mutable [`SourceMap`] recording files and expansion frames.
/// * `sink` - Mutable [`DiagnosticSink`] collecting preprocessor errors and warnings.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::ResourceLimitExceeded`] if `COPY` depth or expanded
/// token budgets are exceeded, or propagates `SourceMap` capacity errors.
pub fn preprocess_source_file_with_env(
    source: PreprocessSourceInput<'_>,
    cfg: &PreprocessConfig<'_>,
    env_vars: &[(String, String)],
    limits: PreprocessLimits,
    source_map: &mut SourceMap,
    sink: &mut DiagnosticSink,
) -> Result<PreprocessedUnit> {
    let PreprocessSourceInput {
        path,
        caller_dir,
        source_text,
    } = source;
    let root_file_id = source_map.add_file(String::from(path), String::from(source_text))?;
    let mut cdf_env = CdfEnv::with_defines_and_env(cfg.initial_defines, env_vars);
    cdf_env.configure_dialect(cfg.dialect_config);
    let root_lines = format::normalize_text(
        root_file_id,
        source_text,
        cfg.initial_format,
        cfg.dialect_config,
        cfg.debug_policy,
        ExpansionId::ROOT,
        sink,
    );
    let mut cdf_filtered = cdf::process_cdf_lines(&root_lines, &mut cdf_env, sink);
    if cfg.debug_policy == DebugLinePolicy::StripDebugLines {
        strip_unactivated_debug_lines(&mut cdf_filtered);
    }
    let mut initial_tokens = Vec::new();
    for book in &cfg.dialect_config.pre_copybooks {
        if let Ok((book_path, book_text)) = cfg
            .copybook_resolver
            .resolve_copybook(book, None, caller_dir)
        {
            let book_fid =
                source_map.add_file(book_path.to_string_lossy().to_string(), book_text.clone())?;
            let book_lines = format::normalize_text(
                book_fid,
                &book_text,
                cfg.initial_format,
                cfg.dialect_config,
                cfg.debug_policy,
                ExpansionId::ROOT,
                sink,
            );
            let book_cdf = cdf::process_cdf_lines(&book_lines, &mut cdf_env, sink);
            initial_tokens.extend(tokenize_normalized_lines_for_dialect(
                &book_cdf,
                cfg.dialect_config,
                sink,
            ));
        }
    }
    initial_tokens.extend(tokenize_normalized_lines_for_dialect(
        &cdf_filtered,
        cfg.dialect_config,
        sink,
    ));
    let invocation_cwd = derive_invocation_cwd(path, caller_dir);
    let root_candidate = Path::new(path)
        .file_name()
        .map_or_else(|| caller_dir.join(path), |fname| caller_dir.join(fname));
    let root_key = std::fs::canonicalize(&root_candidate)
        .map_or_else(|_| String::from(path), |p| p.to_string_lossy().to_string());
    let mut active_copy_stack = vec![root_key];
    let copy_expanded = copy::expand_copy_tokens_with_cwd(
        &initial_tokens,
        (caller_dir, &invocation_cwd),
        (cfg, limits),
        &mut cdf_env,
        source_map,
        sink,
        &mut active_copy_stack,
    )?;
    check_replace_era_conformance(&copy_expanded, cfg.dialect_config, sink);
    let final_tokens = apply_replace_statements_with_mode(
        &copy_expanded,
        limits.max_expanded_tokens,
        cfg.dialect_config.partial_replace_literal_src,
        source_map,
        sink,
    )?;
    let _ignored = core::hint::black_box(&(SourceSpan::new));
    let root_eof_offset =
        coblang_common::ByteOffset::new(u32::try_from(source_text.len()).unwrap_or(0));
    Ok(PreprocessedUnit {
        root_file_id,
        root_eof_offset,
        root_lines,
        active_lines: cdf_filtered,
        tokens: final_tokens,
        cdf_env,
    })
}

/// Derives the root invocation working directory by stripping relative directory components of `path`
/// from `caller_dir` (e.g. `path = "SUB/prog.cob"`, `caller_dir = "/sbx/SUB"` -> `"/sbx"`).
///
/// # Arguments
///
/// * `path` - Display/relative path passed to `preprocess_source_file`.
/// * `caller_dir` - Parent directory of the primary source file.
#[must_use]
fn derive_invocation_cwd(path: &str, caller_dir: &Path) -> std::path::PathBuf {
    let rel = Path::new(path);
    if rel.is_absolute() {
        return caller_dir.to_path_buf();
    }
    let mut cur = caller_dir.to_path_buf();
    if let Some(parent) = rel.parent() {
        for comp in parent.components() {
            if matches!(comp, std::path::Component::Normal(_)) {
                let _ignored = cur.pop();
            }
        }
    }
    cur
}

/// Clears `LineIndicator::DebugD` code text in units whose `WITH DEBUGGING MODE` clause was pruned by CDF (`>>IF`).
///
/// # Arguments
///
/// * `lines` - Mutable CDF-filtered [`NormalizedLine`] slice.
fn strip_unactivated_debug_lines(lines: &mut [NormalizedLine]) {
    let mut unit_debug_on = false;
    let mut prev_was_debugging = false;
    for line in lines {
        if line.indicator == LineIndicator::DebugD {
            if !unit_debug_on {
                line.code.clear();
            }
            continue;
        }
        let words: Vec<String> = line
            .code
            .split(|c: char| c.is_ascii_whitespace() || matches!(c, '.' | ',' | ';'))
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        for w in &words {
            if matches!(w.as_str(), "PROGRAM-ID" | "FUNCTION-ID" | "CLASS-ID") {
                unit_debug_on = false;
                prev_was_debugging = false;
            } else if prev_was_debugging && w == "MODE" {
                unit_debug_on = true;
                prev_was_debugging = false;
            } else {
                prev_was_debugging = w == "DEBUGGING";
            }
        }
    }
}
