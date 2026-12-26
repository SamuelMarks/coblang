//! `#![forbid(unsafe_code)]` provenance-preserving `EXEC SQL ... END-EXEC` and
//! `EXEC CICS ... END-EXEC` preprocessor lowering hook (`Phase G7`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::fmt::Write as _;

use coblang_common::{CoblangError, Result, SourceSpan};
use coblang_diag::{ExpansionKind, SourceMap};

use crate::format::MarginZone;
use crate::pseudo_text::{PpToken, PpTokenKind, SpacingHint};

/// Embedded SQL (`EXEC SQL ... END-EXEC`) lowering backend selected by `-fexec-sql=...`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ExecSqlBackend {
    /// Leave tokens untouched (`EXEC SQL` disabled).
    #[default]
    Disabled,
    /// Lower to clean-room `OCSQL*` `CALL` runtime ABI (`-fexec-sql=ocsql`).
    Ocsql,
    /// Lower to clean-room `GIXSQL*` `CALL` runtime ABI (`-fexec-sql=gixsql`).
    Gixsql,
    /// Delegate block body to an external precompiler program via [`SqlPreprocessorPort`] (`-fexec-sql=external:<prog>`).
    ExternalProgram(String),
}

impl ExecSqlBackend {
    /// Parses `-fexec-sql=<spec>` (`"none"`, `"ocsql"`, `"gixsql"`, or `"external:<prog>"`).
    ///
    /// # Arguments
    ///
    /// * `spec` - CLI option value following `-fexec-sql=`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `spec` is empty or unrecognized.
    pub fn parse_cli_value(spec: &str) -> Result<Self> {
        let trimmed = spec.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "none" | "off" | "no" => Ok(Self::Disabled),
            "ocsql" => Ok(Self::Ocsql),
            "gixsql" => Ok(Self::Gixsql),
            _ => {
                if let Some(rest) = trimmed
                    .strip_prefix("external:")
                    .or_else(|| trimmed.strip_prefix("EXTERNAL:"))
                {
                    let prog = rest.trim();
                    if !prog.is_empty() {
                        return Ok(Self::ExternalProgram(String::from(prog)));
                    }
                }
                Err(CoblangError::InvalidDomainValue {
                    domain_type: "ExecSqlBackend",
                    value: String::from(trimmed),
                    reason: String::from(
                        "expected `ocsql`, `gixsql`, `none`, or `external:<program>`",
                    ),
                })
            }
        }
    }
}

/// Embedded CICS (`EXEC CICS ... END-EXEC`) lowering backend selected by `-fexec-cics=...`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ExecCicsBackend {
    /// Leave tokens untouched (`EXEC CICS` disabled).
    #[default]
    Disabled,
    /// Lower to clean-room `CALL "DFHEI1"` parameter blocks (`-fexec-cics=dfhei1`).
    Dfhei1,
    /// Delegate block body to an external CICS translator via [`SqlPreprocessorPort`] (`-fexec-cics=external:<prog>`).
    ExternalProgram(String),
}

impl ExecCicsBackend {
    /// Parses `-fexec-cics=<spec>` (`"none"`, `"dfhei1"`, or `"external:<prog>"`).
    ///
    /// # Arguments
    ///
    /// * `spec` - CLI option value following `-fexec-cics=`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `spec` is empty or unrecognized.
    pub fn parse_cli_value(spec: &str) -> Result<Self> {
        let trimmed = spec.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "none" | "off" | "no" => Ok(Self::Disabled),
            "dfhei1" | "cics" => Ok(Self::Dfhei1),
            _ => {
                if let Some(rest) = trimmed
                    .strip_prefix("external:")
                    .or_else(|| trimmed.strip_prefix("EXTERNAL:"))
                {
                    let prog = rest.trim();
                    if !prog.is_empty() {
                        return Ok(Self::ExternalProgram(String::from(prog)));
                    }
                }
                Err(CoblangError::InvalidDomainValue {
                    domain_type: "ExecCicsBackend",
                    value: String::from(trimmed),
                    reason: String::from("expected `dfhei1`, `none`, or `external:<program>`"),
                })
            }
        }
    }
}

/// Trait port abstracting delegation of `EXEC SQL` / `EXEC CICS` blocks to external vendor precompilers.
pub trait SqlPreprocessorPort: std::fmt::Debug + Send + Sync {
    /// Invokes external precompiler `program` on `body` and returns replacement COBOL source text.
    ///
    /// # Arguments
    ///
    /// * `program` - External precompiler executable name (`db2`, `procob`, `ecpg`, etc.).
    /// * `kind` - [`coblang_common::ExecStatementKind`] (`Sql` or `Cics`).
    /// * `body` - Raw inner tokens joined from inside `EXEC ... END-EXEC`.
    /// * `location` - Strongly-typed `file:line:col` diagnostic locus.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ExecPreprocess`] if the external precompiler is unavailable or rejects `body`.
    fn preprocess_external(
        &self,
        program: &str,
        kind: coblang_common::ExecStatementKind,
        body: &str,
        location: &coblang_common::SourceLocus,
    ) -> Result<String>;
}

/// Default freestanding [`SqlPreprocessorPort`] rejecting external process execution when unconfigured.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoExternalSqlPreprocessor;

impl SqlPreprocessorPort for NoExternalSqlPreprocessor {
    /// Returns [`CoblangError::ExecPreprocess`] indicating no external precompiler adapter is attached.
    ///
    /// # Arguments
    ///
    /// * `program` - Requested external precompiler binary.
    /// * `kind` - [`coblang_common::ExecStatementKind`] (`Sql` or `Cics`).
    /// * `body` - Raw block text (unused).
    /// * `location` - Strongly-typed source locus.
    ///
    /// # Errors
    ///
    /// Always returns [`CoblangError::ExecPreprocess`].
    fn preprocess_external(
        &self,
        program: &str,
        kind: coblang_common::ExecStatementKind,
        body: &str,
        location: &coblang_common::SourceLocus,
    ) -> Result<String> {
        _ = body;
        Err(CoblangError::ExecPreprocess {
            kind,
            location: location.clone(),
            reason: format!(
                "external precompiler `{program}` is not configured in freestanding mode"
            ),
        })
    }
}

/// Configuration for [`lower_exec_blocks_in_tokens`].
#[derive(Debug)]
pub struct ExecPreprocessConfig<'a> {
    /// Active `EXEC SQL` lowering mode.
    pub sql_backend: &'a ExecSqlBackend,
    /// Active `EXEC CICS` lowering mode.
    pub cics_backend: &'a ExecCicsBackend,
    /// External precompiler delegation port.
    pub external_port: &'a dyn SqlPreprocessorPort,
}

/// Active `EXEC SQL WHENEVER ...` exception-routing state across a compilation unit.
#[derive(Debug, Clone, Default)]
struct SqlWheneverState {
    /// Optional `GO TO` target paragraph for `WHENEVER SQLERROR` (`SQLCODE < 0`).
    sqlerror: Option<String>,
    /// Optional `GO TO` target paragraph for `WHENEVER NOT FOUND` (`SQLCODE = 100`).
    not_found: Option<String>,
    /// Optional `GO TO` target paragraph for `WHENEVER SQLWARNING` (`SQLCODE > 0 AND SQLCODE NOT = 100`).
    sqlwarning: Option<String>,
}

/// Extracted `:host-var` and optional `:ind-var` reference inside an `EXEC SQL` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlHostBinding {
    /// COBOL host variable identifier without leading `:`.
    pub host_var: String,
    /// Optional null-indicator COBOL variable identifier without leading `:`.
    pub indicator_var: Option<String>,
}

/// Scans `tokens` for `EXEC SQL ... END-EXEC` and `EXEC CICS ... END-EXEC` blocks when enabled,
/// synthesizing COBOL Working-Storage / `CALL` tokens linked to the original `SourceSpan` via `SourceMap`.
///
/// # Arguments
///
/// * `tokens` - Post-`COPY`/`REPLACE` preprocessor token stream.
/// * `cfg` - [`ExecPreprocessConfig`] specifying SQL/CICS backends.
/// * `source_map` - Mutable [`SourceMap`] recording [`ExpansionKind`] provenance frames.
///
/// # Errors
///
/// Returns [`CoblangError::ExecPreprocess`] on unterminated `EXEC` blocks or external precompiler errors.
pub fn lower_exec_blocks_in_tokens(
    tokens: &[PpToken],
    cfg: &ExecPreprocessConfig<'_>,
    source_map: &mut SourceMap,
) -> Result<Vec<PpToken>> {
    if *cfg.sql_backend == ExecSqlBackend::Disabled
        && *cfg.cics_backend == ExecCicsBackend::Disabled
    {
        return Ok(tokens.to_vec());
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut whenever = SqlWheneverState::default();
    let mut idx = 0_usize;

    while let Some(tok) = tokens.get(idx) {
        if tok.kind == PpTokenKind::Word
            && tok.text.eq_ignore_ascii_case("EXEC")
            && let Some(kind_tok) = tokens.get(idx + 1)
            && kind_tok.kind == PpTokenKind::Word
        {
            if kind_tok.text.eq_ignore_ascii_case("SQL")
                && *cfg.sql_backend != ExecSqlBackend::Disabled
            {
                let (end_idx, end_span, body_slice) = collect_until_end_exec(
                    tokens,
                    idx,
                    tok.span,
                    coblang_common::ExecStatementKind::Sql,
                    source_map,
                )?;
                let mut prov_span = merge_block_span(tok.span, end_span);
                let exp_id = source_map.record_expansion(
                    prov_span.expansion_id,
                    prov_span,
                    ExpansionKind::ReplaceStatement,
                )?;
                prov_span.expansion_id = exp_id;
                lower_one_sql_block(
                    body_slice,
                    cfg,
                    &mut whenever,
                    prov_span,
                    source_map,
                    &mut out,
                )?;
                idx = end_idx + 1;
                continue;
            }
            if kind_tok.text.eq_ignore_ascii_case("CICS")
                && *cfg.cics_backend != ExecCicsBackend::Disabled
            {
                let (end_idx, end_span, body_slice) = collect_until_end_exec(
                    tokens,
                    idx,
                    tok.span,
                    coblang_common::ExecStatementKind::Cics,
                    source_map,
                )?;
                let mut prov_span = merge_block_span(tok.span, end_span);
                let exp_id = source_map.record_expansion(
                    prov_span.expansion_id,
                    prov_span,
                    ExpansionKind::ReplaceStatement,
                )?;
                prov_span.expansion_id = exp_id;
                lower_one_cics_block(body_slice, cfg, prov_span, source_map, &mut out)?;
                idx = end_idx + 1;
                continue;
            }
        }
        out.push(tok.clone());
        idx += 1;
    }
    Ok(out)
}

/// Finds the matching `END-EXEC` token for an `EXEC SQL` or `EXEC CICS` block starting at `exec_idx`.
///
/// # Arguments
///
/// * `tokens` - Full preprocessor token slice.
/// * `exec_idx` - Index of the opening `EXEC` token.
/// * `open_span` - Span of the opening `EXEC` token.
/// * `kind` - [`coblang_common::ExecStatementKind`] (`Sql` or `Cics`).
/// * `source_map` - [`SourceMap`] used to format `file:line:col` on missing `END-EXEC`.
///
/// # Errors
///
/// Returns [`CoblangError::ExecPreprocess`] if EOF is reached before `END-EXEC`.
fn collect_until_end_exec<'a>(
    tokens: &'a [PpToken],
    exec_idx: usize,
    open_span: SourceSpan,
    kind: coblang_common::ExecStatementKind,
    source_map: &SourceMap,
) -> Result<(usize, SourceSpan, &'a [PpToken])> {
    let body_start = exec_idx + 2;
    let mut probe = body_start;
    while let Some(t) = tokens.get(probe) {
        if t.kind == PpTokenKind::Word && t.text.eq_ignore_ascii_case("END-EXEC") {
            let slice = tokens.get(body_start..probe).unwrap_or(&[]);
            return Ok((probe, t.span, slice));
        }
        probe += 1;
    }
    let loc_str = format_span_location(open_span, source_map);
    Err(CoblangError::ExecPreprocess {
        kind,
        location: loc_str,
        reason: String::from("unterminated embedded block missing `END-EXEC`"),
    })
}

/// Lowers a single `EXEC SQL ... END-EXEC` body into `out` with `prov_span` provenance.
///
/// # Arguments
///
/// * `body` - Inner [`PpToken`] slice between `EXEC SQL` and `END-EXEC`.
/// * `cfg` - Active [`ExecPreprocessConfig`].
/// * `whenever` - Mutable [`SqlWheneverState`] updated by `WHENEVER` directives.
/// * `prov_span` - Expansion-linked [`SourceSpan`] pointing to the original `EXEC SQL` block.
/// * `source_map` - [`SourceMap`] for external error locations.
/// * `out` - Destination token vector.
///
/// # Errors
///
/// Returns [`CoblangError::ExecPreprocess`] on invalid `EXEC SQL` directives or external precompiler failure.
fn lower_one_sql_block(
    body: &[PpToken],
    cfg: &ExecPreprocessConfig<'_>,
    whenever: &mut SqlWheneverState,
    prov_span: SourceSpan,
    source_map: &SourceMap,
    out: &mut Vec<PpToken>,
) -> Result<()> {
    if let ExecSqlBackend::ExternalProgram(prog) = cfg.sql_backend {
        let joined = join_body_text(body);
        let loc_str = format_span_location(prov_span, source_map);
        let cob_text = cfg.external_port.preprocess_external(
            prog,
            coblang_common::ExecStatementKind::Sql,
            &joined,
            &loc_str,
        )?;
        emit_synthetic_cobol_fragment(&cob_text, prov_span, out);
        return Ok(());
    }
    let prefix = match cfg.sql_backend {
        ExecSqlBackend::Gixsql => "GIXSQL",
        _ => "OCSQL",
    };
    let Some(first) = body.first() else {
        return Err(CoblangError::ExecPreprocess {
            kind: coblang_common::ExecStatementKind::Sql,
            location: format_span_location(prov_span, source_map),
            reason: String::from("empty EXEC SQL block"),
        });
    };
    let head = first.text.to_ascii_uppercase();
    let second_up = body.get(1).map(|t| t.text.to_ascii_uppercase());

    if head == "INCLUDE" && second_up.as_deref() == Some("SQLCA") {
        emit_sqlca_record(prov_span, out);
        return Ok(());
    }
    if (head == "BEGIN" || head == "END")
        && second_up.as_deref() == Some("DECLARE")
        && body
            .get(2)
            .is_some_and(|t| t.text.eq_ignore_ascii_case("SECTION"))
    {
        return Ok(());
    }
    if head == "WHENEVER" {
        apply_sql_whenever(body, whenever, prov_span, source_map)?;
        return Ok(());
    }

    let (clean_sql, bindings) = extract_sql_query_and_host_bindings(body);
    let entry_suffix = classify_sql_entry_suffix(&head);
    let callee = format!("\"{prefix}{entry_suffix}\"");
    let sql_lit = quote_cobol_string_literal(&clean_sql);

    let mut stmt = format!("CALL {callee} USING SQLCA {sql_lit}");
    for bind in &bindings {
        stmt.push(' ');
        stmt.push_str(&bind.host_var);
        if let Some(ind) = &bind.indicator_var {
            stmt.push(' ');
            stmt.push_str(ind);
        }
    }
    stmt.push_str(" END-CALL");
    append_whenever_checks(&mut stmt, whenever);
    emit_synthetic_cobol_fragment(&stmt, prov_span, out);
    Ok(())
}

/// Lowers a single `EXEC CICS ... END-EXEC` body into `CALL "DFHEI1" ...` tokens with `prov_span`.
///
/// # Arguments
///
/// * `body` - Inner [`PpToken`] slice between `EXEC CICS` and `END-EXEC`.
/// * `cfg` - Active [`ExecPreprocessConfig`].
/// * `prov_span` - Expansion-linked [`SourceSpan`] pointing to the original `EXEC CICS` block.
/// * `source_map` - [`SourceMap`] for external error locations.
/// * `out` - Destination token vector.
///
/// # Errors
///
/// Returns [`CoblangError::ExecPreprocess`] on empty `EXEC CICS` blocks or external translator failure.
fn lower_one_cics_block(
    body: &[PpToken],
    cfg: &ExecPreprocessConfig<'_>,
    prov_span: SourceSpan,
    source_map: &SourceMap,
    out: &mut Vec<PpToken>,
) -> Result<()> {
    if let ExecCicsBackend::ExternalProgram(prog) = cfg.cics_backend {
        let joined = join_body_text(body);
        let loc_str = format_span_location(prov_span, source_map);
        let cob_text = cfg.external_port.preprocess_external(
            prog,
            coblang_common::ExecStatementKind::Cics,
            &joined,
            &loc_str,
        )?;
        emit_synthetic_cobol_fragment(&cob_text, prov_span, out);
        return Ok(());
    }
    let Some(cmd_tok) = body.first() else {
        return Err(CoblangError::ExecPreprocess {
            kind: coblang_common::ExecStatementKind::Cics,
            location: format_span_location(prov_span, source_map),
            reason: String::from("empty EXEC CICS command"),
        });
    };
    let verb = cmd_tok.text.to_ascii_uppercase();
    let args = extract_cics_parenthesized_args(body);
    let mut stmt = format!(
        "CALL \"DFHEI1\" USING {}",
        quote_cobol_string_literal(&verb)
    );
    for arg in &args {
        stmt.push(' ');
        stmt.push_str(arg);
    }
    stmt.push_str(" END-CALL");
    emit_synthetic_cobol_fragment(&stmt, prov_span, out);
    Ok(())
}

/// Updates `whenever` from `EXEC SQL WHENEVER {SQLERROR|SQLWARNING|NOT FOUND} {CONTINUE|GO TO lbl}`.
///
/// # Arguments
///
/// * `body` - Tokens beginning with `WHENEVER`.
/// * `whenever` - Mutable [`SqlWheneverState`].
/// * `prov_span` - Span for error location formatting.
/// * `source_map` - [`SourceMap`] for error location formatting.
///
/// # Errors
///
/// Returns [`CoblangError::ExecPreprocess`] if the condition or target action is malformed.
fn apply_sql_whenever(
    body: &[PpToken],
    whenever: &mut SqlWheneverState,
    prov_span: SourceSpan,
    source_map: &SourceMap,
) -> Result<()> {
    let words: Vec<String> = body.iter().map(|t| t.text.to_ascii_uppercase()).collect();
    let (cond_kind, action_pos) = match (
        words.get(1).map(String::as_str),
        words.get(2).map(String::as_str),
    ) {
        (Some("SQLERROR"), _) => (0_u8, 2_usize),
        (Some("SQLWARNING"), _) => (1_u8, 2_usize),
        (Some("NOT"), Some("FOUND")) => (2_u8, 3_usize),
        _ => {
            return Err(CoblangError::ExecPreprocess {
                kind: coblang_common::ExecStatementKind::Sql,
                location: format_span_location(prov_span, source_map),
                reason: String::from(
                    "expected `SQLERROR`, `SQLWARNING`, or `NOT FOUND` after `WHENEVER`",
                ),
            });
        }
    };
    let target = match (
        words.get(action_pos).map(String::as_str),
        words.get(action_pos + 1).map(String::as_str),
        words.get(action_pos + 2),
    ) {
        (Some("CONTINUE"), _, _) => None,
        (Some("GO"), Some("TO"), Some(lbl)) => Some(lbl.clone()),
        (Some("GOTO" | "GO"), Some(lbl), _) => Some(String::from(lbl)),
        _ => {
            return Err(CoblangError::ExecPreprocess {
                kind: coblang_common::ExecStatementKind::Sql,
                location: format_span_location(prov_span, source_map),
                reason: String::from("expected `CONTINUE` or `GO TO <label>` in `WHENEVER`"),
            });
        }
    };
    match cond_kind {
        0 => whenever.sqlerror = target,
        1 => whenever.sqlwarning = target,
        _ => whenever.not_found = target,
    }
    Ok(())
}

/// Appends active `WHENEVER` `IF SQLCODE ... GO TO ... END-IF` clauses to `stmt`.
///
/// # Arguments
///
/// * `stmt` - Mutable COBOL statement text buffer.
/// * `whenever` - Active [`SqlWheneverState`].
fn append_whenever_checks(stmt: &mut String, whenever: &SqlWheneverState) {
    if let Some(lbl) = &whenever.sqlerror {
        let _ignored = write!(stmt, " IF SQLCODE < 0 GO TO {lbl} END-IF");
    }
    if let Some(lbl) = &whenever.not_found {
        let _ignored = write!(stmt, " IF SQLCODE = 100 GO TO {lbl} END-IF");
    }
    if let Some(lbl) = &whenever.sqlwarning {
        let _ignored = write!(
            stmt,
            " IF SQLCODE > 0 AND SQLCODE NOT = 100 GO TO {lbl} END-IF"
        );
    }
}

/// Extracts `("?...", Vec<SqlHostBinding>)` from `EXEC SQL` tokens, replacing `:host[:ind]` with `?`.
///
/// # Arguments
///
/// * `body` - Inner `EXEC SQL` token slice.
#[must_use]
pub fn extract_sql_query_and_host_bindings(body: &[PpToken]) -> (String, Vec<SqlHostBinding>) {
    let mut sql = String::new();
    let mut bindings = Vec::new();
    let mut idx = 0_usize;
    while let Some(tok) = body.get(idx) {
        if tok.kind == PpTokenKind::Colon
            && let Some(hv) = body.get(idx + 1)
            && hv.kind == PpTokenKind::Word
        {
            let (ind_var, step) = if body
                .get(idx + 2)
                .is_some_and(|t| t.kind == PpTokenKind::Colon)
                && let Some(iv) = body.get(idx + 3)
                && iv.kind == PpTokenKind::Word
            {
                (Some(iv.text.clone()), 4_usize)
            } else {
                (None, 2_usize)
            };
            if !sql.is_empty() && !sql.ends_with('(') {
                sql.push(' ');
            }
            sql.push('?');
            bindings.push(SqlHostBinding {
                host_var: hv.text.clone(),
                indicator_var: ind_var,
            });
            idx += step;
            continue;
        }
        if !sql.is_empty()
            && !matches!(
                tok.kind,
                PpTokenKind::RParen | PpTokenKind::SeparatorPunct | PpTokenKind::Period
            )
            && !sql.ends_with('(')
        {
            sql.push(' ');
        }
        sql.push_str(&tok.text);
        idx += 1;
    }
    (sql, bindings)
}

/// Extracts parenthesized argument tokens from `EXEC CICS VERB OPT1(ARG1) OPT2(ARG2) ...`.
///
/// # Arguments
///
/// * `body` - Inner `EXEC CICS` token slice.
#[must_use]
fn extract_cics_parenthesized_args(body: &[PpToken]) -> Vec<String> {
    let mut args = Vec::new();
    let mut idx = 1_usize;
    while let Some(tok) = body.get(idx) {
        if tok.kind == PpTokenKind::LParen {
            let mut depth = 1_u32;
            let mut cur = String::new();
            idx += 1;
            while let Some(inner) = body.get(idx) {
                if inner.kind == PpTokenKind::LParen {
                    depth += 1;
                } else if inner.kind == PpTokenKind::RParen {
                    depth -= 1;
                    if depth == 0 {
                        idx += 1;
                        break;
                    }
                }
                if !cur.is_empty() {
                    cur.push(' ');
                }
                cur.push_str(&inner.text);
                idx += 1;
            }
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                args.push(String::from(trimmed));
            }
            continue;
        }
        idx += 1;
    }
    args
}

/// Maps the leading SQL keyword to its clean-room runtime entrypoint suffix (`EXEC`, `OPEN`, `FTCH`, etc.).
///
/// # Arguments
///
/// * `head_upper` - Uppercase leading SQL verb.
#[must_use]
fn classify_sql_entry_suffix(head_upper: &str) -> &'static str {
    match head_upper {
        "CONNECT" => "CONN",
        "DECLARE" => "DECL",
        "OPEN" => "OPEN",
        "FETCH" => "FTCH",
        "CLOSE" => "CLOS",
        "COMMIT" => "CMIT",
        "ROLLBACK" => "RLBK",
        "SELECT" => "SLCT",
        _ => "EXEC",
    }
}

/// Emits the standard clean-room `01 SQLCA` Working-Storage hierarchy into `out`.
///
/// # Arguments
///
/// * `prov_span` - Expansion-linked [`SourceSpan`] of `EXEC SQL INCLUDE SQLCA END-EXEC`.
/// * `out` - Destination token stream.
fn emit_sqlca_record(prov_span: SourceSpan, out: &mut Vec<PpToken>) {
    let sqlca_cob = concat!(
        "01 SQLCA. ",
        "05 SQLCAID PIC X(8) VALUE \"SQLCA   \". ",
        "05 SQLCABC PIC S9(9) COMP-5 VALUE 136. ",
        "05 SQLCODE PIC S9(9) COMP-5 VALUE 0. ",
        "05 SQLERRM. ",
        "49 SQLERRML PIC S9(4) COMP-5 VALUE 0. ",
        "49 SQLERRMC PIC X(70) VALUE SPACES. ",
        "05 SQLSTATE PIC X(5) VALUE \"00000\""
    );
    emit_synthetic_cobol_fragment(sqlca_cob, prov_span, out);
}

/// Tokenizes a synthesized clean-room COBOL source snippet into [`PpToken`]s carrying `prov_span`.
///
/// # Arguments
///
/// * `fragment` - Valid COBOL statement or data-description fragment.
/// * `prov_span` - Provenance [`SourceSpan`] attached to every emitted token.
/// * `out` - Destination token accumulator.
fn emit_synthetic_cobol_fragment(fragment: &str, prov_span: SourceSpan, out: &mut Vec<PpToken>) {
    let bytes = fragment.as_bytes();
    let mut idx = 0_usize;
    let mut first = true;
    while let Some(&b) = bytes.get(idx) {
        if b.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        let spacing = if first {
            first = false;
            SpacingHint::Newline
        } else {
            SpacingHint::Space
        };
        match b {
            b'.' => {
                out.push(PpToken {
                    text: String::from("."),
                    kind: PpTokenKind::Period,
                    zone: MarginZone::AreaB,
                    spacing: SpacingHint::Tight,
                    span: prov_span,
                });
                idx += 1;
            }
            b'(' => {
                out.push(PpToken {
                    text: String::from("("),
                    kind: PpTokenKind::LParen,
                    zone: MarginZone::AreaB,
                    spacing: SpacingHint::Tight,
                    span: prov_span,
                });
                idx += 1;
            }
            b')' => {
                out.push(PpToken {
                    text: String::from(")"),
                    kind: PpTokenKind::RParen,
                    zone: MarginZone::AreaB,
                    spacing: SpacingHint::Tight,
                    span: prov_span,
                });
                idx += 1;
            }
            b'"' | b'\'' => {
                let quote = b;
                let start = idx;
                idx += 1;
                while let Some(&cur) = bytes.get(idx) {
                    idx += 1;
                    if cur == quote {
                        if bytes.get(idx).copied() == Some(quote) {
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                }
                let lit_slice = fragment.get(start..idx).unwrap_or("\"\"");
                out.push(PpToken {
                    text: String::from(lit_slice),
                    kind: PpTokenKind::StringLiteral,
                    zone: MarginZone::AreaB,
                    spacing,
                    span: prov_span,
                });
            }
            _ => {
                let start = idx;
                while let Some(&cur) = bytes.get(idx) {
                    if cur.is_ascii_whitespace() || matches!(cur, b'.' | b'(' | b')' | b'"' | b'\'')
                    {
                        break;
                    }
                    idx += 1;
                }
                let word = fragment.get(start..idx).unwrap_or("");
                out.push(PpToken {
                    text: String::from(word),
                    kind: PpTokenKind::Word,
                    zone: MarginZone::AreaB,
                    spacing,
                    span: prov_span,
                });
            }
        }
    }
}

/// Joins `body` token texts with single spaces for external precompiler delegation.
///
/// # Arguments
///
/// * `body` - Inner `EXEC` block tokens.
#[must_use]
fn join_body_text(body: &[PpToken]) -> String {
    let mut s = String::new();
    for t in body {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&t.text);
    }
    s
}

/// Escapes `raw` into a double-quoted COBOL string literal (`"` doubled as `""`).
///
/// # Arguments
///
/// * `raw` - Unquoted text.
#[must_use]
fn quote_cobol_string_literal(raw: &str) -> String {
    let escaped = raw.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

/// Merges `start` and `end` spans when they reside in the same [`coblang_common::FileId`].
///
/// # Arguments
///
/// * `start` - Opening `EXEC` token span.
/// * `end` - Closing `END-EXEC` token span.
#[must_use]
const fn merge_block_span(start: SourceSpan, end: SourceSpan) -> SourceSpan {
    start.merge(end)
}

/// Resolves `span` into a strongly-typed [`coblang_common::SourceLocus`] via `source_map` (falling back to `<exec>:1:1`).
///
/// # Arguments
///
/// * `span` - Target [`SourceSpan`].
/// * `source_map` - [`SourceMap`] resolving `span.file_id`.
#[must_use]
fn format_span_location(span: SourceSpan, source_map: &SourceMap) -> coblang_common::SourceLocus {
    source_map.get_file(span.file_id).map_or_else(
        |_| coblang_common::SourceLocus::synthetic("<exec>"),
        |file| {
            let (line, col) = file.resolve_line_col(span.start).unwrap_or((
                coblang_common::LineNumber::ONE,
                coblang_common::ColumnNumber::ONE,
            ));
            coblang_common::SourceLocus::new(file.path(), line, col)
        },
    )
}
