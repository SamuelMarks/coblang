//! Cohesive `input_output_section` submodule for `ident_env`.

use crate::ast::{
    AltKeySuppression, AlternateKeySpec, AssignClauseFlavor, AssignModifier, AssignTarget,
    AssignTargetMeta, DuplicatePolicy, FileControlEntry, FileOrganization, IoControlParagraph,
    LockModeSpec, RecordKeySpec, SameAreaClause, SameAreaKind, SelectSyntaxMeta, SharingModeSpec,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{SourceSpan, SymbolId};

impl Parser<'_> {
    /// Parses `RECORD`, `ALTERNATE`, `FILE STATUS`, `LOCK`, or `SHARING` `SELECT` sub-clauses, returning `true` if matched.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Opening span of the candidate sub-clause.
    /// * `entry` - Mutable [`FileControlEntry`].
    pub(super) fn try_parse_select_key_or_status_clause(
        &mut self,
        cl_sp: SourceSpan,
        entry: &mut FileControlEntry,
    ) -> bool {
        if self.consume_word("RECORD") {
            if self.consume_word("DELIMITER") {
                let _ignored = self.consume_word("IS");
                if let Some((rd_sym, rd_sp)) = self.eat_any_word_or_string_sym() {
                    let preceded_org = entry.organization_clause_count == 0;
                    entry
                        .syntax_meta
                        .record_delimiters
                        .push((rd_sym, rd_sp, preceded_org));
                }
            } else {
                let rk_span = self.current_span();
                let _ignored = self.consume_word("KEY");
                let _ignored = self.consume_word("IS");
                let (split_name, segments, seg_spans) = self.parse_key_segments_with_spans();
                self.consume_record_key_trailers(entry);
                entry.syntax_meta.record_key_seg_spans = seg_spans;
                entry.record_key = Some(RecordKeySpec {
                    split_name,
                    segments,
                    span: rk_span,
                });
            }
        } else if self.consume_word("ALTERNATE") {
            let (ak, seg_spans) = self.parse_alternate_key_clause_with_spans(entry);
            entry.syntax_meta.alt_key_seg_spans.push(seg_spans);
            entry.alternate_keys.push(ak);
        } else if self.consume_word_pair("FILE", "STATUS") || self.consume_word("STATUS") {
            if self.dialect.is_strict_standard_cobol()
                && matches!(
                    self.dialect.base_dialect,
                    coblang_common::Dialect::Cobol60
                        | coblang_common::Dialect::Cobol61
                        | coblang_common::Dialect::Cobol61Extended
                        | coblang_common::Dialect::Cobol65
                        | coblang_common::Dialect::Cobol68
                )
            {
                self.sink.emit(coblang_diag::Diagnostic::error(
                    coblang_diag::DiagnosticCode::E0009DialectUnconformable,
                    Some(cl_sp),
                    format!(
                        "FILE STATUS clause does not conform to {}",
                        self.dialect.base_dialect.display_label()
                    ),
                ));
            }
            entry.syntax_meta.file_status_span = Some(cl_sp);
            let _ignored = self.consume_word("IS");
            entry.file_status = Some(self.parse_simple_qualified_syms());
            if !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                let second = self.parse_simple_qualified_syms();
                if !second.is_empty() {
                    self.skip_separators();
                    entry.syntax_meta.secondary_status_span = Some(self.current_span());
                    entry.secondary_status = Some(second);
                }
            }
        } else if self.consume_word("LOCK") {
            let (l_mode, l_hint) = self.parse_lock_mode_clause(&mut entry.syntax_meta);
            entry.lock_mode = Some(l_mode);
            if l_hint != coblang_common::FileLockBatchHint::None {
                entry.lock_batch_hint = l_hint;
            }
        } else if self.consume_word("SHARING") {
            self.reject_in_pre_cobol2002("SHARING clause", cl_sp);
            let _ignored = self.consume_word("WITH");
            entry.sharing_mode = if self.consume_word("NO") {
                let _ignored = self.consume_word("OTHER");
                Some(SharingModeSpec::NoOther)
            } else if self.consume_word("READ") {
                let _ignored = self.consume_word("ONLY");
                Some(SharingModeSpec::ReadOnly)
            } else {
                let _ignored = self.consume_word("ALL");
                let _ignored = self.consume_word("OTHER");
                Some(SharingModeSpec::AllOther)
            };
        } else {
            return false;
        }
        true
    }

    /// Parses `PADDING`, `COLLATING`, `PASSWORD`, and obsolete (`FILE-LIMIT`, `TRACK-*`, `ACTUAL`) `SELECT` sub-clauses.
    ///
    /// # Arguments
    ///
    /// * `cl_sp` - Opening span of the candidate sub-clause.
    /// * `entry` - Mutable [`FileControlEntry`].
    pub(super) fn parse_select_tail_or_obsolete_clause(
        &mut self,
        cl_sp: SourceSpan,
        entry: &mut FileControlEntry,
    ) {
        if self.consume_word("PADDING") {
            let _ignored = self.consume_word("CHARACTER");
            let _ignored = self.consume_word("IS");
            entry.padding_char = self.eat_any_word_or_string_sym().map(|p| p.0);
        } else if self.at_word("COLLATING") {
            self.parse_collating_select_clause(entry);
        } else if self.consume_word("PASSWORD") {
            let _ignored = self.consume_word("IS");
            if let Some((pw_sym, _)) = self.eat_any_word_or_string_sym() {
                entry.syntax_meta.password_clauses.push((pw_sym, cl_sp));
            }
        } else if self.consume_any_word(&["FILE-LIMIT", "FILE-LIMITS"]) {
            let _ignored = self.consume_any_word(&["IS", "ARE"]);
            while !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                self.advance();
            }
            self.skip_separators();
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("FILE-LIMIT", self.current_span()));
        } else if self.consume_word("TRACK-AREA") {
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("TRACK-AREA", cl_sp));
            let _ignored = self.consume_word("IS");
            while !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("TRACK-LIMIT") {
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("TRACK-LIMIT", cl_sp));
            let _ignored = self.consume_word("IS");
            while !self.at_end_or_period() && !is_select_clause_keyword(self.current_word()) {
                self.advance();
            }
        } else if self.consume_word("ACTUAL") {
            entry
                .syntax_meta
                .obsolete_clauses
                .push(("ACTUAL KEY", cl_sp));
            let _ignored = self.consume_word("KEY");
            let _ignored = self.consume_word("IS");
            let ak_path = self.parse_simple_qualified_syms();
            if !ak_path.is_empty() {
                entry.syntax_meta.actual_key = Some((ak_path, cl_sp));
            }
        } else {
            self.advance();
        }
    }

    /// Consumes optional `[WITH NO DUPLICATES]` / `[PASSWORD IS sym]` trailers on a primary `RECORD KEY`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`FileControlEntry`] receiving password metadata.
    pub(super) fn consume_record_key_trailers(&mut self, entry: &mut FileControlEntry) {
        loop {
            let sp = self.current_span();
            if self.consume_word("WITH") {
                let _ignored = self.consume_word("NO");
                let _ignored = self.consume_word("DUPLICATES");
            } else if self.consume_word_pair("NO", "DUPLICATES") || self.consume_word("DUPLICATES")
            {
                // Allowed noise on primary RECORD KEY.
            } else if self.consume_word("PASSWORD") {
                let _ignored = self.consume_word("IS");
                if let Some((pw_sym, _)) = self.eat_any_word_or_string_sym() {
                    entry.syntax_meta.password_clauses.push((pw_sym, sp));
                }
            } else {
                break;
            }
        }
    }

    /// Parses `COLLATING [SEQUENCE] [OF|FOR] [ALPHANUMERIC|NATIONAL|<key>] [IS] <alphabet>` inside `SELECT`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`FileControlEntry`].
    pub(super) fn parse_collating_select_clause(&mut self, entry: &mut FileControlEntry) {
        let col_sp = self.current_span();
        self.advance();
        let _ignored = self.consume_word("SEQUENCE");
        let had_of_for = self.consume_any_word(&["OF", "FOR"]);
        if self.consume_word("NATIONAL") {
            let _ignored = self.consume_word("IS");
            let _ignored = self.eat_word();
            entry.syntax_meta.national_collating_spans.push(col_sp);
        } else if self.consume_word("ALPHANUMERIC") || !had_of_for {
            let _ignored = self.consume_word("IS");
            entry.collating_sequence = self.eat_word().map(|t| t.0);
            entry.syntax_meta.collating_span = Some(col_sp);
        } else if let Some((key_sym, _, _)) = self.eat_word() {
            let _ignored = self.consume_word("IS");
            if let Some((alpha_sym, _, _)) = self.eat_word() {
                entry
                    .syntax_meta
                    .key_collating_clauses
                    .push((key_sym, alpha_sym, col_sp));
            }
        }
    }

    /// Parses `LOCK [MODE] [IS] {EXCLUSIVE|AUTOMATIC|MANUAL} [WITH LOCK ON ...] [MASS-UPDATE|BULK-ADDITION]`.
    ///
    /// # Arguments
    ///
    /// * `meta` - Mutable [`SelectSyntaxMeta`] receiving vendor compatibility warnings.
    pub(super) fn parse_lock_mode_clause(
        &mut self,
        meta: &mut SelectSyntaxMeta,
    ) -> (LockModeSpec, coblang_common::FileLockBatchHint) {
        let _ignored = self.consume_word("MODE");
        let _ignored = self.consume_word("IS");
        let mode = if self.consume_word("EXCLUSIVE") {
            LockModeSpec::Exclusive
        } else if self.consume_word("AUTOMATIC") {
            LockModeSpec::Automatic
        } else {
            let _ignored = self.consume_word("MANUAL");
            LockModeSpec::Manual
        };
        let mut batch_hint = coblang_common::FileLockBatchHint::None;
        loop {
            let sp = self.current_span();
            if self.consume_word("MASS-UPDATE") {
                batch_hint = coblang_common::FileLockBatchHint::MassUpdate;
                meta.unimplemented_clauses.push(("WITH MASS-UPDATE", sp));
                continue;
            }
            if self.consume_word("BULK-ADDITION") {
                batch_hint = coblang_common::FileLockBatchHint::BulkAddition;
                meta.unimplemented_clauses.push(("WITH BULK-ADDITION", sp));
                continue;
            }
            if self.consume_word("MULTIPLE") {
                meta.lock_cardinality = crate::ast::LockRecordCardinality::MultipleRecords;
                continue;
            }
            if self.consume_any_word(&["WITH", "LOCK", "ON", "RECORDS", "ROLLBACK"]) {
                continue;
            }
            if self.at_word("RECORD")
                && !self.at_word_pair("RECORD", "KEY")
                && !self.at_word_pair("RECORD", "DELIMITER")
                && !self.at_word_pair("RECORD", "SEQUENTIAL")
            {
                self.advance();
                continue;
            }
            break;
        }
        (mode, batch_hint)
    }

    /// Parses one or more targets in `ASSIGN TO ...`.
    ///
    /// # Arguments
    ///
    /// * `default_file_sym` - Enclosing `SELECT` file connector symbol (fallback for standalone `DISK`/`PRINTER`).
    /// * `lead_using` - Whether `USING` or `VARYING` immediately followed `ASSIGN [TO]`.
    /// * `targets` - Output target list.
    /// * `assign_meta` - Output per-target syntax metadata list.
    pub(super) fn parse_assign_targets(
        &mut self,
        default_file_sym: SymbolId,
        mut lead_using: bool,
        targets: &mut Vec<AssignTarget>,
        assign_meta: &mut Vec<AssignTargetMeta>,
    ) -> bool {
        let mut saw_line_advancing = false;
        while !self.at_end_or_period()
            && (!is_select_clause_keyword(self.current_word())
                || self.at_word_pair("LINE", "ADVANCING"))
        {
            let target_off = self.current_span().start.as_u32();
            if self.consume_word_pair("LINE", "ADVANCING") {
                saw_line_advancing = true;
                let _ignored = self.consume_word("FILE");
            }
            let kw_sp = self.current_span();
            let (flavor, mut modifier) = self.parse_assign_flavor_and_modifier(&mut lead_using);
            if self.consume_word_pair("LINE", "ADVANCING") {
                saw_line_advancing = true;
                let _ignored = self.consume_word("FILE");
            }
            if modifier == AssignModifier::Unspecified
                && let Some(&(_, dir_mod)) = self
                    .word_directives
                    .assign_directives
                    .iter()
                    .rfind(|&&(off, _)| off <= target_off)
            {
                modifier = dir_mod;
            }
            if matches!(modifier, AssignModifier::Disk | AssignModifier::Printer)
                && flavor == AssignClauseFlavor::Standard
                && (self.at_end_or_period() || is_select_clause_keyword(self.current_word()))
            {
                targets.push(AssignTarget::Name {
                    sym: default_file_sym,
                    modifier,
                });
                assign_meta.push(AssignTargetMeta {
                    flavor,
                    diag_span: kw_sp,
                });
                break;
            }
            if matches!(self.peek().kind, TokenKind::StringLit { .. }) {
                let (lit, lit_sp) = self
                    .eat_any_word_or_string_sym()
                    .unwrap_or((SymbolId::new(0), kw_sp));
                if modifier == AssignModifier::Printer {
                    targets.push(AssignTarget::Name {
                        sym: lit,
                        modifier: AssignModifier::Printer,
                    });
                } else {
                    targets.push(AssignTarget::Literal(lit));
                }
                assign_meta.push(AssignTargetMeta {
                    flavor,
                    diag_span: lit_sp,
                });
            } else if let Some((sym, var_sp, _)) = self.eat_word() {
                if matches!(self.sym_str(sym), "DISPLAY" | "KEYBOARD") {
                    targets.push(AssignTarget::Device(sym));
                } else {
                    targets.push(AssignTarget::Name { sym, modifier });
                }
                let next_sp = self.current_span();
                self.emit_assign_flavor_diagnostic(flavor, kw_sp, next_sp);
                assign_meta.push(AssignTargetMeta {
                    flavor,
                    diag_span: var_sp,
                });
            } else {
                break;
            }
        }
        saw_line_advancing
    }

    /// Consumes optional `USING`/`VARYING`, `DYNAMIC`, `EXTERNAL`, `DISK [FROM]`, or `PRINTER` prefixes on an `ASSIGN` target.
    ///
    /// # Arguments
    ///
    /// * `lead_using` - Mutable flag indicating a leading `USING` / `VARYING` before the first target.
    pub(super) fn parse_assign_flavor_and_modifier(
        &mut self,
        lead_using: &mut bool,
    ) -> (AssignClauseFlavor, AssignModifier) {
        let mut flavor = if *lead_using {
            *lead_using = false;
            AssignClauseFlavor::UsingOrVarying
        } else if self.consume_any_word(&["USING", "VARYING"]) {
            AssignClauseFlavor::UsingOrVarying
        } else {
            AssignClauseFlavor::Standard
        };
        let modifier = if flavor == AssignClauseFlavor::UsingOrVarying {
            AssignModifier::Dynamic
        } else if self.consume_word("DYNAMIC") {
            let _ignored = self.consume_word("DISK");
            flavor = AssignClauseFlavor::ExplicitDynamicOrExternal;
            AssignModifier::Dynamic
        } else if self.consume_word("EXTERNAL") {
            let _ignored = self.consume_word("DISK");
            flavor = AssignClauseFlavor::ExplicitDynamicOrExternal;
            AssignModifier::External
        } else if self.consume_word("DISK") {
            if self.consume_any_word(&["USING", "VARYING"]) {
                flavor = AssignClauseFlavor::UsingOrVarying;
                AssignModifier::Dynamic
            } else if self.consume_word("FROM") {
                flavor = AssignClauseFlavor::DiskFrom;
                AssignModifier::Disk
            } else {
                AssignModifier::Disk
            }
        } else if self.consume_word("PRINTER") {
            AssignModifier::Printer
        } else {
            AssignModifier::Unspecified
        };
        (flavor, modifier)
    }

    /// Dispatches dialect feature-rule checks for `USING`/`VARYING`, `DISK FROM`, or `EXTERNAL`/`DYNAMIC` `ASSIGN` targets.
    ///
    /// # Arguments
    ///
    /// * `flavor` - Parsed [`AssignClauseFlavor`].
    /// * `kw_sp` - Span of the leading `ASSIGN` target modifier keyword.
    /// * `next_sp` - Span immediately following the consumed target identifier.
    pub(super) fn emit_assign_flavor_diagnostic(
        &mut self,
        flavor: AssignClauseFlavor,
        kw_sp: SourceSpan,
        next_sp: SourceSpan,
    ) {
        match flavor {
            AssignClauseFlavor::UsingOrVarying => {
                self.emit_assign_syntax_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignUsingVariable,
                    "ASSIGN USING/VARYING variable used",
                    next_sp,
                );
            }
            AssignClauseFlavor::DiskFrom => {
                self.emit_assign_syntax_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignDiskFrom,
                    "ASSIGN DISK FROM used",
                    next_sp,
                );
            }
            AssignClauseFlavor::ExplicitDynamicOrExternal => {
                self.emit_assign_syntax_feature_rule(
                    coblang_diag::FeatureRuleKey::AssignExtDyn,
                    "ASSIGN EXTERNAL/DYNAMIC used",
                    kw_sp,
                );
            }
            AssignClauseFlavor::Standard => {}
        }
    }

    /// Emits a dialect feature-rule warning or error for syntactic `ASSIGN` sub-clauses.
    ///
    /// # Arguments
    ///
    /// * `rule_key` - `.conf` feature key.
    /// * `msg` - Diagnostic message.
    /// * `span` - Source span at reduction point.
    pub(super) fn emit_assign_syntax_feature_rule(
        &mut self,
        rule_key: coblang_diag::FeatureRuleKey,
        msg: &str,
        span: SourceSpan,
    ) {
        let Some(&disp) = self.dialect.feature_rules.get(&rule_key) else {
            return;
        };
        match disp {
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable => {
                self.emit_syntax_error(span, msg);
            }
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete => {
                self.sink.emit(coblang_diag::Diagnostic::warning(
                    coblang_diag::DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Others,
                    Some(span),
                    String::from(msg),
                ));
            }
        }
    }

    /// Parses `{[LINE] SEQUENTIAL | RELATIVE | INDEXED}`.
    pub(super) fn parse_file_organization(&mut self) -> FileOrganization {
        if self.consume_word("LINE") {
            let _ignored = self.consume_word("SEQUENTIAL");
            FileOrganization::LineSequential
        } else if self.consume_word("RELATIVE") {
            FileOrganization::Relative
        } else if self.at_word("INDEXED") {
            let idx_sp = self.current_span();
            self.advance();
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::IndexedOrganization,
                "ORGANIZATION IS INDEXED",
                idx_sp,
            );
            FileOrganization::Indexed
        } else {
            let _ignored = self.consume_word("RECORD");
            let _ignored = self.consume_word("BINARY");
            let _ignored = self.consume_word("SEQUENTIAL");
            FileOrganization::Sequential
        }
    }

    /// Parses `ALTERNATE [RECORD] [KEY] [IS] ... [WITH [NO] DUPLICATES] [PASSWORD IS ...] [SUPPRESS WHEN ...]`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Enclosing [`FileControlEntry`] receiving optional `PASSWORD` clauses.
    pub(super) fn parse_alternate_key_clause_with_spans(
        &mut self,
        entry: &mut FileControlEntry,
    ) -> (AlternateKeySpec, Vec<SourceSpan>) {
        let ak_span = self.current_span();
        let _ignored = self.consume_word("RECORD");
        let _ignored = self.consume_word("KEY");
        let _ignored = self.consume_word("IS");
        let (split_name, segments, seg_spans) = self.parse_key_segments_with_spans();
        let mut duplicates = DuplicatePolicy::Unique;
        let mut suppression = None;
        loop {
            let sp = self.current_span();
            if self.consume_word("WITH") {
                if self.consume_word_pair("NO", "DUPLICATES") {
                    duplicates = DuplicatePolicy::Unique;
                } else if self.consume_word("DUPLICATES") {
                    duplicates = DuplicatePolicy::WithDuplicates;
                }
            } else if self.consume_word_pair("NO", "DUPLICATES") {
                duplicates = DuplicatePolicy::Unique;
            } else if self.consume_word("DUPLICATES") {
                duplicates = DuplicatePolicy::WithDuplicates;
            } else if self.consume_word("PASSWORD") {
                let _ignored = self.consume_word("IS");
                if let Some((pw_sym, _)) = self.eat_any_word_or_string_sym() {
                    entry.syntax_meta.password_clauses.push((pw_sym, sp));
                }
            } else if self.consume_word("SUPPRESS") {
                let _ignored = self.consume_word("WHEN");
                let is_all = self.consume_word("ALL");
                if let Some((lit_sym, _)) = self.eat_any_word_or_string_sym() {
                    suppression = Some(if is_all {
                        AltKeySuppression::WhenAll(lit_sym)
                    } else {
                        AltKeySuppression::WhenLiteral(lit_sym)
                    });
                }
            } else {
                break;
            }
        }
        (
            AlternateKeySpec {
                split_name,
                segments,
                duplicates,
                suppression,
                span: ak_span,
            },
            seg_spans,
        )
    }

    /// Parses primary or split key segments alongside each segment's starting [`SourceSpan`].
    pub(super) fn parse_key_segments_with_spans(
        &mut self,
    ) -> (Option<SymbolId>, Vec<Vec<SymbolId>>, Vec<SourceSpan>) {
        let first_sp = self.current_span();
        let first = self.parse_simple_qualified_syms();
        if self.peek().kind == TokenKind::Eq || self.consume_word("SOURCE") {
            if self.peek().kind == TokenKind::Eq {
                self.advance();
            } else {
                let _ignored = self.consume_word("IS");
            }
            let mut segs = Vec::new();
            let mut spans = Vec::new();
            while !self.at_split_key_end() {
                let seg_sp = self.current_span();
                let seg = self.parse_simple_qualified_syms();
                if seg.is_empty() {
                    break;
                }
                segs.push(seg);
                spans.push(seg_sp);
            }
            (first.first().copied(), segs, spans)
        } else if first.is_empty() {
            (None, Vec::new(), Vec::new())
        } else {
            if !self.at_split_key_end() {
                self.emit_syntax_error(
                    self.current_span(),
                    "syntax error, unexpected Identifier, expecting SEQUENTIAL",
                );
                while !self.at_split_key_end() {
                    self.advance();
                }
            }
            (None, vec![first], vec![first_sp])
        }
    }

    /// Returns `true` when at `.`, EOF, a `SELECT` clause keyword, `WITH`/`NO`/`DUPLICATES`, `PASSWORD`, or `SUPPRESS`.
    #[must_use]
    pub(super) fn at_split_key_end(&self) -> bool {
        self.at_end_or_period()
            || is_select_clause_keyword(self.current_word())
            || matches!(
                self.current_word(),
                Some("WITH" | "NO" | "DUPLICATES" | "SUPPRESS" | "PASSWORD")
            )
    }

    /// Parses `base [{IN|OF} qual ...]` into `Vec<SymbolId>`.
    pub(crate) fn parse_simple_qualified_syms(&mut self) -> Vec<SymbolId> {
        let mut path = Vec::new();
        let Some((base, _, _)) = self.eat_word() else {
            return path;
        };
        path.push(base);
        while self.consume_any_word(&["IN", "OF"]) {
            if let Some((q, _, _)) = self.eat_word() {
                path.push(q);
            } else {
                break;
            }
        }
        path
    }

    /// Parses `I-O-CONTROL.` clauses (`SAME [RECORD | SORT | SORT-MERGE] AREA FOR ...`).
    ///
    /// # Arguments
    ///
    /// * `ioc` - Mutable [`IoControlParagraph`].
    pub(super) fn parse_io_control(&mut self, ioc: &mut IoControlParagraph) {
        while !self.at_eof() && !self.starts_after_env_division() {
            if self.consume_period() {
                continue;
            }
            if self.consume_word("SAME") {
                let sp = self.current_span();
                let kind = if self.consume_word("RECORD") {
                    SameAreaKind::RecordArea
                } else if self.consume_any_word(&["SORT", "SORT-MERGE"]) {
                    SameAreaKind::SortMergeArea
                } else {
                    SameAreaKind::BufferArea
                };
                let _ignored = self.consume_word("AREA");
                let _ignored = self.consume_word("FOR");
                let mut files = Vec::new();
                while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                    if let Some((f, _, _)) = self.eat_word() {
                        files.push(f);
                    } else {
                        break;
                    }
                }
                ioc.same_areas.push(SameAreaClause {
                    kind,
                    files,
                    span: sp,
                });
            } else if self.at_word("APPLY") {
                self.advance();
                if self.consume_word("COMMIT") {
                    let _ignored = self.consume_word("ON");
                    while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                        if let Some((sym, sp, _)) = self.eat_word() {
                            ioc.apply_commit_targets.push((sym, sp));
                        } else {
                            break;
                        }
                    }
                } else {
                    while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                        self.advance();
                    }
                    self.skip_separators();
                    ioc.obsolete_clauses
                        .push(("DOS/VS APPLY phrase", self.current_span()));
                }
            } else if self.at_word("MULTIPLE") {
                let mult_sp = self.current_span();
                self.advance();
                ioc.obsolete_clauses.push(("MULTIPLE FILE TAPE", mult_sp));
                while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                    self.advance();
                }
            } else if self.at_word("RERUN") {
                let rr_sp = self.current_span();
                self.advance();
                ioc.obsolete_clauses.push(("RERUN", rr_sp));
                while !self.at_env_clause_end(&["SAME", "MULTIPLE", "APPLY", "RERUN"]) {
                    self.advance();
                }
            } else {
                self.advance();
            }
        }
    }

    /// Returns `true` if the current token is `TokenKind::Period`.
    #[must_use]
    pub(crate) fn at_period(&self) -> bool {
        self.peek_non_sep_at(0)
            .is_some_and(|t| t.kind == TokenKind::Period)
    }

    /// Returns `true` when at EOF, `.`, or the start of an `IDENTIFICATION`/major-division header.
    #[must_use]
    pub(super) fn at_id_clause_end(&self) -> bool {
        self.at_end_or_period() || self.starts_division_or_id_para()
    }

    /// Returns `true` when at EOF, post-`ENVIRONMENT` boundary, or any word in `stop_words`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Paragraph header words terminating the current paragraph.
    #[must_use]
    pub(super) fn at_env_para_stop(&self, stop_words: &[&str]) -> bool {
        self.at_eof()
            || self.starts_after_env_division()
            || self.current_word().is_some_and(|w| stop_words.contains(&w))
    }

    /// Returns `true` when at EOF, `.`, post-`ENVIRONMENT` boundary, or any word in `stop_words`.
    ///
    /// # Arguments
    ///
    /// * `stop_words` - Clause/paragraph header words terminating the current clause.
    #[must_use]
    pub(super) fn at_env_clause_end(&self, stop_words: &[&str]) -> bool {
        self.at_end_or_period() || self.at_env_para_stop(stop_words)
    }

    /// Returns `true` when positioned at `ENVIRONMENT`, `DATA`, `PROCEDURE`, or `END <unit>`.
    #[must_use]
    pub(crate) fn starts_major_division(&self) -> bool {
        (matches!(
            self.current_word(),
            Some("ENVIRONMENT" | "DATA" | "PROCEDURE")
        ) && self.peek_word_at(1, "DIVISION"))
            || self.starts_after_env_division()
    }

    /// Returns `true` when positioned at `OPTIONS`, `AUTHOR`..`REMARKS`, or a major division.
    #[must_use]
    pub(super) fn starts_division_or_id_para(&self) -> bool {
        matches!(
            self.current_word(),
            Some(
                "OPTIONS"
                    | "AUTHOR"
                    | "INSTALLATION"
                    | "DATE-WRITTEN"
                    | "DATE-COMPILED"
                    | "SECURITY"
                    | "REMARKS"
            )
        ) || self.starts_major_division()
    }

    /// Returns `true` when positioned at `DATA DIVISION`, `PROCEDURE DIVISION`, `FACTORY`, `OBJECT`, or `END <unit>`.
    #[must_use]
    pub(crate) fn starts_after_env_division(&self) -> bool {
        (matches!(self.current_word(), Some("DATA" | "PROCEDURE"))
            && self.peek_word_at(1, "DIVISION"))
            || (matches!(
                self.current_word(),
                Some(
                    "FILE"
                        | "WORKING-STORAGE"
                        | "LOCAL-STORAGE"
                        | "LINKAGE"
                        | "REPORT"
                        | "SCREEN"
                        | "COMMUNICATION"
                )
            ) && self.peek_word_at(1, "SECTION"))
            || matches!(self.current_word(), Some("FACTORY" | "OBJECT"))
            || self.starts_nested_program()
            || self.at_end_unit_header()
    }

    /// Returns the canonical uppercase string of the `offset`-th non-separator word token.
    ///
    /// # Arguments
    ///
    /// * `offset` - Logical token offset.
    #[must_use]
    pub(crate) fn peek_word_str_at(&self, offset: usize) -> Option<&str> {
        let tok = self.peek_non_sep_at(offset)?;
        if let TokenKind::Word { sym, .. } = tok.kind {
            let resolved = self.kw_str(sym);
            (!resolved.is_empty()).then_some(resolved)
        } else {
            None
        }
    }
}

/// Checks whether `w` begins a new `SELECT` sub-clause.
///
/// # Arguments
///
/// * `w` - Optional current uppercase keyword.
#[must_use]
pub(super) fn is_select_clause_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "ASSIGN"
                | "ORGANIZATION"
                | "SEQUENTIAL"
                | "LINE"
                | "RELATIVE"
                | "INDEXED"
                | "ACCESS"
                | "RECORD"
                | "ALTERNATE"
                | "FILE"
                | "FILE-LIMIT"
                | "FILE-LIMITS"
                | "TRACK-AREA"
                | "TRACK-LIMIT"
                | "ACTUAL"
                | "PASSWORD"
                | "STATUS"
                | "LOCK"
                | "PADDING"
                | "COLLATING"
                | "RESERVE"
                | "SHARING"
                | "SELECT"
        )
    )
}
