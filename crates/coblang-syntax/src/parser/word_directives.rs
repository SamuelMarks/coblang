//! `>>COBOL-WORDS` and Micro Focus `$SET` reserved-word alias/override table builder.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner};
use coblang_pp::{LineIndicator, NormalizedLine};

/// Call convention mode set by a `>> CALL-CONVENTION` compiler directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallConvDirectiveKind {
    /// Default/dynamic COBOL call convention (`COBOL` / `DYNAMIC` / `EXTERN` / `STDCALL`).
    DynamicOrOther,
    /// `>> CALL-CONVENTION STATIC` convention (`syn_misc/0059`).
    Static,
}

/// Precomputed reserved-word alias, removal, and unsupported-reservation table for [`crate::parser::Parser`].
#[derive(Debug, Clone, Default)]
pub(crate) struct WordDirectiveTable {
    /// Alias `SymbolId` -> canonical target keyword `SymbolId` (`EQUATE`, `SUBSTITUTE`, `ADDSYN`, `MAKESYN`, `OVERRIDE`).
    pub(crate) word_aliases: BTreeMap<SymbolId, SymbolId>,
    /// Keywords explicitly unreserved via `-fnot-reserved=`, `UNDEFINE`, `REMOVE`, `SUBSTITUTE`, or `OVERRIDE`.
    pub(crate) unreserved_syms: BTreeSet<SymbolId>,
    /// User-added reserved words with no grammar support (`RESERVE "cat"` / `ADDRSV "cat"`).
    pub(crate) unsupported_reserved_syms: BTreeSet<SymbolId>,
    /// Ordered `(byte_offset, AssignModifier)` overrides from `$SET ASSIGN "EXTERNAL"` / `"DYNAMIC"`.
    pub(crate) assign_directives: Vec<(u32, crate::ast::AssignModifier)>,
    /// Ordered `(byte_offset, is_binary)` overrides from `$SET COMP-1(BINARY)` / `$SET COMP1 "float"`.
    pub(crate) comp1_directives: Vec<(u32, bool)>,
    /// Ordered `(byte_offset, CallConvDirectiveKind)` overrides from `>> CALL-CONVENTION`.
    pub(crate) call_conv_directives: Vec<(u32, CallConvDirectiveKind)>,
}

impl WordDirectiveTable {
    /// Builds a [`WordDirectiveTable`] from `dialect` and preprocessed `root_lines`.
    ///
    /// # Arguments
    ///
    /// * `dialect` - Active [`DialectConfig`].
    /// * `root_lines` - Normalized root source lines containing `>>COBOL-WORDS` and `$SET` directives.
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `sink` - Mutable [`DiagnosticSink`] for directive validation diagnostics.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning reserved or aliased words.
    pub(crate) fn from_dialect_and_lines(
        dialect: &DialectConfig,
        root_lines: &[NormalizedLine],
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Result<Self> {
        let mut table = Self::default();
        let mut base_reserved = DialectConfig::for_dialect(dialect.base_dialect).reserved_words;
        extend_core_grammar_words(&mut base_reserved);
        let mut active_reserved = dialect.reserved_words.clone();
        extend_core_grammar_words(&mut active_reserved);

        for w in &dialect.explicit_not_reserved_words {
            active_reserved.remove(w);
            let sym = interner.intern(w)?;
            table.unreserved_syms.insert(sym);
        }

        for spec in &dialect.explicit_reserved_words {
            table.apply_cli_reserved_spec(
                spec,
                &base_reserved,
                &mut active_reserved,
                interner,
                sink,
            )?;
        }

        for ln in root_lines {
            if ln.indicator == LineIndicator::VendorDirectiveDollar {
                table.eval_mf_set_line(
                    &ln.code,
                    ln.span,
                    &base_reserved,
                    &mut active_reserved,
                    interner,
                    sink,
                )?;
            } else {
                let trimmed = ln.code.trim_start();
                if let Some(rest) = trimmed.strip_prefix('$') {
                    table.eval_mf_set_line(
                        rest,
                        ln.span,
                        &base_reserved,
                        &mut active_reserved,
                        interner,
                        sink,
                    )?;
                } else if let Some(rest) = strip_cobol_words_prefix(trimmed) {
                    table.eval_cobol_words_line(
                        rest,
                        ln.span,
                        &base_reserved,
                        &mut active_reserved,
                        interner,
                        sink,
                    )?;
                } else if let Some(conv_kind) = parse_call_convention_directive(trimmed) {
                    table
                        .call_conv_directives
                        .push((ln.span.start.as_u32(), conv_kind));
                } else if is_quoted_source_format_directive(trimmed) {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(ln.span),
                        String::from("PROGRAM-ID header missing"),
                    ));
                }
            }
        }
        Ok(table)
    }

    /// Evaluates a single `>>COBOL-WORDS ...` directive body.
    ///
    /// # Arguments
    ///
    /// * `body` - Directive text following `>>COBOL-WORDS`.
    /// * `span` - Source line span.
    /// * `base_reserved` - Immutable default reserved word set.
    /// * `active_reserved` - Mutable active reserved word set.
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `sink` - Mutable [`DiagnosticSink`].
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning directive word arguments.
    fn eval_cobol_words_line(
        &mut self,
        body: &str,
        span: SourceSpan,
        base_reserved: &BTreeSet<String>,
        active_reserved: &mut BTreeSet<String>,
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Result<()> {
        let toks = scan_directive_tokens(body);
        let Some(verb) = toks.first() else {
            return Ok(());
        };
        let verb_up = verb.to_ascii_uppercase();
        let args = toks.get(1..).unwrap_or(&[]);
        match verb_up.as_str() {
            "EQUATE" => {
                self.apply_pair_list(
                    args,
                    ("WITH", PairRule::Equate, span),
                    (base_reserved, active_reserved),
                    interner,
                    sink,
                )?;
            }
            "SUBSTITUTE" => {
                self.apply_pair_list(
                    args,
                    ("BY", PairRule::Substitute, span),
                    (base_reserved, active_reserved),
                    interner,
                    sink,
                )?;
            }
            "RESERVE" => {
                for raw in args {
                    self.reserve_word(raw, base_reserved, active_reserved, interner)?;
                }
            }
            "UNDEFINE" => {
                for raw in args {
                    let up = raw.to_ascii_uppercase();
                    if active_reserved.remove(&up) {
                        let sym = interner.intern(raw)?;
                        self.unreserved_syms.insert(sym);
                        self.unsupported_reserved_syms.remove(&sym);
                        self.word_aliases.remove(&sym);
                    } else {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0001Preprocessor,
                            Some(span),
                            format!("'{up}' is not a reserved word, so cannot be removed"),
                        ));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Evaluates a Micro Focus `$SET` reserved-word manipulation directive (`ADDRSV`, `ADDSYN`, `MAKESYN`, `OVERRIDE`, `REMOVE`).
    ///
    /// # Arguments
    ///
    /// * `code` - Normalized `$` line payload (with leading `$` removed).
    /// * `span` - Source line span.
    /// * `base_reserved` - Immutable default reserved word set.
    /// * `active_reserved` - Mutable active reserved word set.
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `sink` - Mutable [`DiagnosticSink`].
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning `$SET` word arguments.
    fn eval_mf_set_line(
        &mut self,
        code: &str,
        span: SourceSpan,
        base_reserved: &BTreeSet<String>,
        active_reserved: &mut BTreeSet<String>,
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Result<()> {
        let toks = scan_directive_tokens(code);
        let Some(first) = toks.first() else {
            return Ok(());
        };
        if !first.eq_ignore_ascii_case("SET") {
            return Ok(());
        }
        let Some(subcmd) = toks.get(1) else {
            return Ok(());
        };
        let args = toks.get(2..).unwrap_or(&[]);
        match subcmd.to_ascii_uppercase().as_str() {
            "ADDRSV" | "ADD-RSV" => {
                for raw in args {
                    self.reserve_word(raw, base_reserved, active_reserved, interner)?;
                }
            }
            "ADDSYN" | "ADD-SYN" => {
                self.apply_pair_list(
                    args,
                    ("=", PairRule::Equate, span),
                    (base_reserved, active_reserved),
                    interner,
                    sink,
                )?;
            }
            "OVERRIDE" => {
                self.apply_pair_list(
                    args,
                    ("=", PairRule::Substitute, span),
                    (base_reserved, active_reserved),
                    interner,
                    sink,
                )?;
            }
            "MAKESYN" | "MAKE-SYN" => {
                self.apply_pair_list(
                    args,
                    ("=", PairRule::MakeSyn, span),
                    (base_reserved, active_reserved),
                    interner,
                    sink,
                )?;
            }
            "REMOVE" => {
                for raw in args {
                    let up = raw.to_ascii_uppercase();
                    if up == "REMOVE" {
                        continue;
                    }
                    let _ignored = active_reserved.remove(&up);
                    let sym = interner.intern(raw)?;
                    self.unreserved_syms.insert(sym);
                    self.unsupported_reserved_syms.remove(&sym);
                    self.word_aliases.remove(&sym);
                }
            }
            "ASSIGN" => {
                let mode_tok = args
                    .iter()
                    .find(|t| *t != "=")
                    .map(|s| s.to_ascii_uppercase());
                if let Some(m) = mode_tok {
                    if m == "EXTERNAL" {
                        self.assign_directives
                            .push((span.start.as_u32(), crate::ast::AssignModifier::External));
                    } else if m == "DYNAMIC" {
                        self.assign_directives
                            .push((span.start.as_u32(), crate::ast::AssignModifier::Dynamic));
                    }
                }
            }
            "COMP-1" | "COMP1" => {
                let mode_tok = args
                    .iter()
                    .find(|t| !matches!(t.as_str(), "=" | "(" | ")"))
                    .map(|s| s.to_ascii_uppercase());
                if let Some(m) = mode_tok {
                    if m == "BINARY" {
                        self.comp1_directives.push((span.start.as_u32(), true));
                    } else if m == "FLOAT" {
                        self.comp1_directives.push((span.start.as_u32(), false));
                    }
                }
            }
            "NOBINARY-COMP-1" | "NO-BINARY-COMP-1" => {
                self.comp1_directives.push((span.start.as_u32(), false));
            }
            "BINARY-COMP-1" => {
                self.comp1_directives.push((span.start.as_u32(), true));
            }
            _ => {}
        }
        Ok(())
    }

    /// Evaluates a single `-freserved=` CLI word or `ALIAS=TARGET` / `ALIAS:TARGET` entry.
    ///
    /// # Arguments
    ///
    /// * `spec` - Normalized CLI reserved-word entry.
    /// * `base_reserved` - Built-in dialect reserved words.
    /// * `active_reserved` - Mutable active reserved word set.
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `sink` - Mutable [`DiagnosticSink`].
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning reserved or aliased words.
    fn apply_cli_reserved_spec(
        &mut self,
        spec: &str,
        base_reserved: &BTreeSet<String>,
        active_reserved: &mut BTreeSet<String>,
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Result<()> {
        if let Some((alias_raw, target_raw)) = spec.split_once('=').or_else(|| spec.split_once(':'))
        {
            let alias_up = alias_raw.trim().trim_end_matches('*').to_ascii_uppercase();
            let target_up = target_raw.trim().to_ascii_uppercase();
            if alias_up.is_empty() || target_up.is_empty() {
                return Ok(());
            }
            if !base_reserved.contains(&target_up) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    None,
                    format!("'{target_up}' is not a default reserved word, so cannot be aliased"),
                ));
                return Ok(());
            }
            let target_sym = interner.intern(&target_up)?;
            let alias_sym = interner.intern(&alias_up)?;
            let resolved_target = self
                .word_aliases
                .get(&target_sym)
                .copied()
                .unwrap_or(target_sym);
            self.unreserved_syms.remove(&alias_sym);
            self.unsupported_reserved_syms.remove(&alias_sym);
            self.word_aliases.insert(alias_sym, resolved_target);
            active_reserved.insert(alias_up);
            return Ok(());
        }
        self.reserve_word(spec, base_reserved, active_reserved, interner)
    }

    /// Applies `(lhs connector rhs)+` pairs under `spec` and reserved-word `sets`.
    ///
    /// # Arguments
    ///
    /// * `args` - Tokenized directive arguments.
    /// * `spec` - `(connector, rule, directive_span)` tuple.
    /// * `sets` - `(base_reserved, active_reserved)` word sets.
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `sink` - Mutable [`DiagnosticSink`].
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning alias and target words.
    fn apply_pair_list(
        &mut self,
        args: &[String],
        spec: (&str, PairRule, SourceSpan),
        sets: (&BTreeSet<String>, &mut BTreeSet<String>),
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Result<()> {
        let (conn, rule, span) = spec;
        let (base_reserved, active_reserved) = sets;
        let mut i = 0_usize;
        while let (Some(lhs), Some(sep), Some(rhs)) =
            (args.get(i), args.get(i + 1), args.get(i + 2))
        {
            if !sep.eq_ignore_ascii_case(conn) {
                i += 1;
                continue;
            }
            i += 3;
            let lhs_up = lhs.to_ascii_uppercase();
            let rhs_up = rhs.to_ascii_uppercase();
            if !base_reserved.contains(&lhs_up) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0001Preprocessor,
                    Some(span),
                    format!("'{lhs_up}' is not a default reserved word, so cannot be aliased"),
                ));
                continue;
            }
            match rule {
                PairRule::MakeSyn => {
                    if !active_reserved.contains(&rhs_up) {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0001Preprocessor,
                            Some(span),
                            format!("'{rhs_up}' is not a reserved word"),
                        ));
                        continue;
                    }
                    let alias_sym = interner.intern(&lhs_up)?;
                    let target_sym = interner.intern(&rhs_up)?;
                    let resolved_target = self
                        .word_aliases
                        .get(&target_sym)
                        .copied()
                        .unwrap_or(target_sym);
                    self.unreserved_syms.remove(&alias_sym);
                    self.word_aliases.insert(alias_sym, resolved_target);
                }
                PairRule::Equate | PairRule::Substitute => {
                    if active_reserved.contains(&rhs_up) {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0001Preprocessor,
                            Some(span),
                            format!("'{rhs_up}' is already reserved"),
                        ));
                        continue;
                    }
                    let target_sym = interner.intern(&lhs_up)?;
                    let alias_sym = interner.intern(&rhs_up)?;
                    let resolved_target = self
                        .word_aliases
                        .get(&target_sym)
                        .copied()
                        .unwrap_or(target_sym);
                    self.unreserved_syms.remove(&alias_sym);
                    self.unsupported_reserved_syms.remove(&alias_sym);
                    self.word_aliases.insert(alias_sym, resolved_target);
                    active_reserved.insert(rhs_up);
                    if rule == PairRule::Substitute {
                        active_reserved.remove(&lhs_up);
                        self.unreserved_syms.insert(target_sym);
                    }
                }
            }
        }
        Ok(())
    }

    /// Marks `raw` as an active reserved word, recording it in `unsupported_reserved_syms` when not built-in.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw word spelling.
    /// * `base_reserved` - Built-in dialect reserved words.
    /// * `active_reserved` - Mutable active reserved word set.
    /// * `interner` - Mutable [`SymbolInterner`].
    ///
    /// # Errors
    ///
    /// Propagates symbol interning capacity errors when interning `raw`.
    fn reserve_word(
        &mut self,
        raw: &str,
        base_reserved: &BTreeSet<String>,
        active_reserved: &mut BTreeSet<String>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let up = raw.to_ascii_uppercase();
        active_reserved.insert(up.clone());
        let sym = interner.intern(raw)?;
        self.unreserved_syms.remove(&sym);
        if !base_reserved.contains(&up) && !self.word_aliases.contains_key(&sym) {
            self.unsupported_reserved_syms.insert(sym);
        }
        Ok(())
    }
}

/// Semantics of a `(lhs, rhs)` reserved-word directive pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairRule {
    /// Keep `lhs` reserved and add `rhs` as an alias (`EQUATE`, `ADDSYN`).
    Equate,
    /// Unreserve `lhs` and replace it with `rhs` (`SUBSTITUTE`, `OVERRIDE`).
    Substitute,
    /// Re-point existing reserved word `lhs` to existing reserved word `rhs` (`MAKESYN`).
    MakeSyn,
}

/// Parses `>> [CALL-CONVENTION] <mode>` on a normalized line when present.
///
/// # Arguments
///
/// * `s` - Trimmed line code.
#[must_use]
fn parse_call_convention_directive(s: &str) -> Option<CallConvDirectiveKind> {
    let after_chevrons = s.strip_prefix(">>")?.trim_start();
    let rest = after_chevrons.get(..15)?;
    if !rest.eq_ignore_ascii_case("CALL-CONVENTION") {
        return None;
    }
    let tail = after_chevrons
        .get(15..)
        .unwrap_or("")
        .trim()
        .trim_end_matches('.');
    if tail.eq_ignore_ascii_case("STATIC") {
        Some(CallConvDirectiveKind::Static)
    } else {
        Some(CallConvDirectiveKind::DynamicOrOther)
    }
}

/// Strips a case-insensitive `>>COBOL-WORDS` prefix (with optional whitespace after `>>`).
///
/// # Arguments
///
/// * `s` - Trimmed line code.
#[must_use]
fn strip_cobol_words_prefix(s: &str) -> Option<&str> {
    let after_chevrons = s.strip_prefix(">>")?.trim_start();
    let rest = after_chevrons.get(..11)?;
    if !rest.eq_ignore_ascii_case("COBOL-WORDS") {
        return None;
    }
    let tail = after_chevrons.get(11..).unwrap_or("");
    if tail
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some(tail)
}

/// Tokenizes a `>>COBOL-WORDS` or `$SET` directive payload into unquoted words and `=` tokens.
///
/// # Arguments
///
/// * `input` - Raw directive string.
#[must_use]
fn scan_directive_tokens(input: &str) -> Vec<String> {
    /// ASCII single-quote byte (`'`).
    const SQ: u8 = 0x27;
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0_usize;
    while let Some(&b) = bytes.get(i) {
        if b.is_ascii_whitespace() || matches!(b, b',' | b';' | b'(' | b')') {
            i += 1;
        } else if b == b'=' {
            out.push(String::from("="));
            i += 1;
        } else if b == b'"' || b == SQ {
            let quote = b;
            i += 1;
            let start = i;
            while let Some(&ch) = bytes.get(i) {
                if ch == quote {
                    break;
                }
                i += 1;
            }
            let seg = input.get(start..i).unwrap_or_default();
            if !seg.is_empty() {
                out.push(String::from(seg));
            }
            if bytes.get(i) == Some(&quote) {
                i += 1;
            }
        } else {
            let start = i;
            while let Some(&ch) = bytes.get(i) {
                if ch.is_ascii_whitespace()
                    || matches!(ch, b',' | b';' | b'(' | b')' | b'=' | b'"' | SQ)
                {
                    break;
                }
                i += 1;
            }
            out.push(String::from(input.get(start..i).unwrap_or_default()));
        }
    }
    out
}

/// Ensures core division/clause keywords (`IDENTIFICATION`, `ID`, `JUST`, `VALUE`, `DIVISION`, `PROGRAM`, `FUNCTION`)
/// are present in `set` for `EQUATE` / `ADDSYN` / `MAKESYN` / `OVERRIDE` validation.
///
/// # Arguments
///
/// * `set` - Mutable default reserved word set.
fn extend_core_grammar_words(set: &mut BTreeSet<String>) {
    for kw in [
        "IDENTIFICATION",
        "ID",
        "DIVISION",
        "PROGRAM",
        "PROGRAM-ID",
        "FUNCTION",
        "FUNCTION-ID",
        "ENVIRONMENT",
        "CONFIGURATION",
        "SECTION",
        "DATA",
        "WORKING-STORAGE",
        "LOCAL-STORAGE",
        "LINKAGE",
        "FILE",
        "FD",
        "SD",
        "PROCEDURE",
        "VALUE",
        "VALUES",
        "PIC",
        "PICTURE",
        "JUST",
        "JUSTIFIED",
        "SYNC",
        "SYNCHRONIZED",
        "CHARACTER",
        "CHARACTERS",
        "COMP",
        "COMP-1",
        "COMP-2",
        "COMP-3",
        "COMP-4",
        "COMP-5",
        "BINARY",
        "BINARY-LONG",
        "DISPLAY",
        "ACCEPT",
        "MOVE",
        "STOP",
        "RUN",
        "GOBACK",
        "CONTINUE",
        "PERFORM",
        "IF",
        "ELSE",
        "END-IF",
        "EVALUATE",
        "WHEN",
        "EXAMINE",
        "BACKGROUND-COLOR",
        "FOREGROUND-COLOR",
        "BYTE-LENGTH",
        "LENGTH",
        "SIZE",
        "CONSTANT",
        "ZERO",
        "ZEROS",
        "ZEROES",
        "SPACE",
        "SPACES",
        "QUOTE",
        "QUOTES",
        "HIGH-VALUE",
        "HIGH-VALUES",
        "LOW-VALUE",
        "LOW-VALUES",
        "ALL",
        "NULL",
        "NULLS",
    ] {
        set.insert(String::from(kw));
    }
}

/// Returns `true` when `trimmed` is `>>SOURCE [FORMAT] [IS] "..."` or `'...'` (a quoted literal format option).
///
/// # Arguments
///
/// * `trimmed` - Leading-whitespace-trimmed normalized source line text.
#[must_use]
fn is_quoted_source_format_directive(trimmed: &str) -> bool {
    let Some(after_arrows) = trimmed.strip_prefix(">>") else {
        return false;
    };
    let mut words = after_arrows.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    if !first.eq_ignore_ascii_case("SOURCE") {
        return false;
    }
    for tok in words {
        if tok.eq_ignore_ascii_case("FORMAT") || tok.eq_ignore_ascii_case("IS") {
            continue;
        }
        return tok.starts_with('"') || tok.starts_with('\'');
    }
    false
}
