//! Cohesive `validate_clauses` submodule for `data`.

use super::{
    ConstExprScanState, ExternalFormPresence, FdEntryClauseAccum, is_bare_usage_keyword,
    match_figurative_word,
};
use crate::ast::{
    Cobol60ClassKind, Cobol60EditKind, Cobol60ElementarySpec, Cobol60PointClause,
    Cobol60PointDirection, Cobol60PointUnit, Cobol60SignPresence, Cobol60SizeClause,
    Cobol60SizeUnit, DataEntry, ExternalLinkage, FdSyntaxMeta, GlobalVisibility, RdEntry,
    ScreenEntry, UsageKind, ValueAtom, ValueClause, ValueRange,
};
use crate::parser::Parser;
use crate::token::TokenKind;
use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};

impl Parser<'_> {
    /// Parses a word-headed [`ValueAtom`] (`LENGTH OF`, `BYTE-LENGTH OF`, `SIZE OF`, figurative constant, or identifier).
    ///
    /// # Arguments
    ///
    /// * `sym` - Leading word [`SymbolId`].
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_word_value_atom(&mut self, sym: SymbolId) -> Result<Option<ValueAtom>> {
        let w = self.kw_str(sym);
        if matches!(w, "LENGTH" | "BYTE-LENGTH" | "SIZE")
            && (self.peek_word_at(1, "OF")
                || matches!(
                    self.peek_non_sep_at(1).map(|t| &t.kind),
                    Some(TokenKind::StringLit { .. } | TokenKind::Word { .. })
                ))
        {
            let is_byte_len = w == "BYTE-LENGTH";
            self.advance();
            let _ignored = self.consume_word("OF");
            let sz = if let TokenKind::StringLit { bytes, prefix } = &self.peek().kind {
                let byte_count = bytes.len();
                let unit_len = if !is_byte_len
                    && matches!(
                        prefix,
                        crate::token::StringPrefix::NationalN
                            | crate::token::StringPrefix::NationalHexNX
                    ) {
                    byte_count / 2
                } else {
                    byte_count
                };
                self.advance();
                u32::try_from(unit_len).unwrap_or(u32::MAX)
            } else {
                let target = self.parse_qualified_name()?;
                self.data_item_sizes.get(&target.base).copied().unwrap_or(1)
            };
            let sz_sym = self.interner.intern(&sz.to_string())?;
            Ok(Some(ValueAtom::Integer(sz_sym)))
        } else if let Some(fig) = match_figurative_word(w) {
            self.advance();
            Ok(Some(ValueAtom::Figurative(fig)))
        } else {
            self.advance();
            Ok(Some(ValueAtom::Identifier(sym)))
        }
    }

    /// Estimates the storage byte size of an elementary [`DataEntry`] from its `PICTURE` and `USAGE`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Parsed [`DataEntry`].
    #[must_use]
    pub(super) fn estimate_elementary_byte_size(&self, entry: &DataEntry) -> Option<u32> {
        if let Some((bl, _)) = entry.flags.utf8_byte_length {
            return Some(bl.max(1));
        }
        if let Some((pic_sym, _)) = entry.picture {
            let pic_raw = self.sym_str(pic_sym);
            let chars = pic_display_char_count(pic_raw).max(1);
            if pic_raw.bytes().any(|b| b.eq_ignore_ascii_case(&b'U'))
                || entry.usage == Some(UsageKind::Utf8)
            {
                return Some(chars.saturating_mul(4));
            }
            let mult = match entry.usage {
                Some(UsageKind::National) => 2,
                Some(UsageKind::PackedDecimal) => return Some(chars.div_ceil(2)),
                Some(
                    UsageKind::Binary | UsageKind::Comp5 | UsageKind::CompX | UsageKind::CompN,
                ) => {
                    if self.sym_str(pic_sym).contains('9') {
                        return Some(match chars {
                            0..=2 => 1,
                            3..=4 => 2,
                            5..=9 => 4,
                            _ => 8,
                        });
                    }
                    1
                }
                _ => 1,
            };
            return Some(chars.saturating_mul(mult));
        }
        if let Some(c60) = entry.flags.cobol60.as_deref()
            && let Some(sz) = c60.size
        {
            return Some(sz.count.max(1));
        }
        match entry.usage.as_ref()? {
            UsageKind::BinaryCharSigned | UsageKind::BinaryCharUnsigned => Some(1),
            UsageKind::BinaryShortSigned | UsageKind::BinaryShortUnsigned => Some(2),
            UsageKind::BinaryLongSigned
            | UsageKind::BinaryLongUnsigned
            | UsageKind::FloatShort
            | UsageKind::FloatDecimal16
            | UsageKind::Index => Some(4),
            UsageKind::BinaryCLongSigned | UsageKind::BinaryCLongUnsigned => {
                Some(u32::from(self.dialect.data_model.c_long_byte_width()))
            }
            UsageKind::BinaryDoubleSigned
            | UsageKind::BinaryDoubleUnsigned
            | UsageKind::FloatLong
            | UsageKind::FloatDecimal34
            | UsageKind::Pointer
            | UsageKind::ProgramPointer
            | UsageKind::FunctionPointer
            | UsageKind::AsyncHandle
            | UsageKind::ObjectReference(_) => Some(8),
            _ => None,
        }
    }

    /// Parses `RD` entries and report groups inside `REPORT SECTION.`.
    ///
    /// # Arguments
    ///
    /// * `out` - Output `RD` list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_report_section(&mut self, out: &mut Vec<RdEntry>) -> Result<()> {
        self.parse_report_section_m18(out)
    }

    /// Parses `01`..`49` screen description entries inside `SCREEN SECTION.`.
    ///
    /// # Arguments
    ///
    /// * `out` - Output screen entry list.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_screen_section(&mut self, out: &mut Vec<ScreenEntry>) -> Result<()> {
        self.parse_screen_section_m19(out)
    }

    /// Peeks whether the current token is an `IntegerLit` (level number candidate).
    #[must_use]
    pub(super) fn peek_level_number(&self) -> Option<u8> {
        let tok = self.peek_non_sep_at(0)?;
        if let TokenKind::IntegerLit(sym) = tok.kind {
            self.sym_str(sym).parse::<u8>().ok()
        } else {
            None
        }
    }

    /// Consumes a level-number `IntegerLit` (`01`..`49`, `66`, `77`, `78`, `88`), diagnosing invalid numbers.
    pub(crate) fn eat_level_number(&mut self) -> Option<(LevelNumber, SourceSpan)> {
        self.skip_separators();
        let tok = self.peek();
        let TokenKind::IntegerLit(sym) = tok.kind else {
            return None;
        };
        let span = tok.span;
        let raw_str = self.sym_str(sym).to_owned();
        self.advance();
        let raw_num = raw_str.parse::<u8>().unwrap_or(0);
        if let Ok(lvl) = LevelNumber::parse(raw_num) {
            Some((lvl, span))
        } else {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("invalid COBOL level-number `{raw_str}`"),
            ));
            Some((LevelNumber::Hierarchy(1), span))
        }
    }

    /// Consumes an unsigned `u32` integer literal if present.
    pub(crate) fn eat_u32_lit(&mut self) -> Option<u32> {
        self.skip_separators();
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let val = self.sym_str(sym).parse::<u32>().ok()?;
            self.advance();
            Some(val)
        } else {
            None
        }
    }

    /// Consumes an `OCCURS` integer bound (literal or `78`-level constant symbol).
    pub(super) fn eat_occurs_bound(&mut self) -> Option<u32> {
        self.skip_separators();
        if matches!(self.peek().kind, TokenKind::Plus | TokenKind::Minus) {
            let sp = self.current_span();
            self.advance();
            if matches!(
                self.peek().kind,
                TokenKind::IntegerLit(_) | TokenKind::DecimalLit { .. }
            ) {
                self.advance();
            }
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(sp),
                String::from("unsigned integer value expected in `OCCURS` bound"),
            ));
            return Some(1);
        }
        if let TokenKind::DecimalLit { sign, .. } = self.peek().kind {
            let sp = self.current_span();
            self.advance();
            let msg = if sign == crate::token::LiteralSign::Unsigned {
                "integer value expected in `OCCURS` bound"
            } else {
                "unsigned integer value expected in `OCCURS` bound"
            };
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0003Syntax,
                Some(sp),
                String::from(msg),
            ));
            return Some(1);
        }
        if let TokenKind::IntegerLit(sym) = self.peek().kind {
            let sp = self.current_span();
            let raw = self.sym_str(sym).to_owned();
            self.advance();
            let trimmed_sign = raw.strip_prefix('+').or_else(|| raw.strip_prefix('-'));
            if trimmed_sign.is_some() {
                self.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0003Syntax,
                    Some(sp),
                    String::from("unsigned integer value expected in `OCCURS` bound"),
                ));
                return Some(1);
            }
            if let Ok(val) = raw.parse::<u128>()
                && val <= i64::MAX as u128
            {
                return Some(u32::try_from(val).unwrap_or(u32::MAX - 1));
            }
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("numeric literal '{raw}' exceeds limit '9223372036854775807'"),
            ));
            return Some(1);
        }
        if let TokenKind::Word { sym, .. } = self.peek().kind
            && let Some(&val) = self.level_78_ints.get(&sym)
        {
            self.advance();
            return Some(val);
        }
        None
    }

    /// Returns `true` when positioned at `PROCEDURE DIVISION` or unit end.
    #[must_use]
    pub(crate) fn starts_after_data_division(&self) -> bool {
        self.at_word_pair("PROCEDURE", "DIVISION")
            || self.at_word("FACTORY")
            || (self.at_word("OBJECT") && !self.peek_word_at(1, "REFERENCE"))
            || self.starts_nested_program()
            || self.at_end_unit_header()
    }

    /// Parses `PIC` / `PICTURE [IS] <picture-string>`, rejecting `PICTURE` under strict `COBOL-60`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving the parsed `PICTURE` string and span.
    pub(super) fn parse_data_picture_clause(&mut self, entry: &mut DataEntry) {
        let pic_kw_sp = self.current_span();
        self.advance();
        if self.dialect.base_dialect == coblang_common::Dialect::Cobol60
            && self.dialect.is_strict_standard_cobol()
        {
            self.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(pic_kw_sp),
                String::from("PICTURE clause does not conform to COBOL-60"),
            ));
        }
        let _ignored = self.consume_word("IS");
        entry.clause_counts.pic_count = entry.clause_counts.pic_count.saturating_add(1);
        if let TokenKind::PictureString(sym) = self.peek().kind {
            let pic_span = self.current_span();
            self.advance();
            entry.picture = Some((sym, pic_span));
        }
    }

    /// Returns `true` when pre-`PICTURE` `COBOL-60`/`61`/`65` elementary Data Division clauses are active.
    #[must_use]
    pub(super) const fn is_cobol60_elementary_clauses_enabled(&self) -> bool {
        matches!(
            self.dialect.base_dialect,
            coblang_common::Dialect::Cobol60
                | coblang_common::Dialect::Cobol61
                | coblang_common::Dialect::Cobol61Extended
                | coblang_common::Dialect::Cobol65
        )
    }

    /// Parses one pre-`PICTURE` `COBOL-60`/`61` elementary clause (`SIZE`, `CLASS`, `POINT LOCATION`, `SIGNED`, or editing).
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving the parsed [`Cobol60ElementarySpec`] field.
    pub(super) fn try_parse_cobol60_elementary_clause(&mut self, entry: &mut DataEntry) -> bool {
        let start = self.current_span();
        if self.consume_word("SIZE") {
            let _ignored = self.consume_word("IS");
            let count = self.eat_u32_lit().unwrap_or(0);
            let unit = if self.consume_any_word(&["CHARACTERS", "CHARACTER"]) {
                Cobol60SizeUnit::Characters
            } else if self.consume_any_word(&["DIGITS", "DIGIT"]) {
                Cobol60SizeUnit::Digits
            } else {
                Cobol60SizeUnit::Unspecified
            };
            Self::ensure_cobol60_spec(entry).size = Some(Cobol60SizeClause {
                count,
                unit,
                span: start.merge(self.current_span()),
            });
            true
        } else if self.consume_word("CLASS") {
            let _ignored = self.consume_word("IS");
            let cls = if self.consume_any_word(&["ALPHANUMERIC", "AN"]) {
                Some(Cobol60ClassKind::Alphanumeric)
            } else if self.consume_any_word(&["NUMERIC", "N"]) {
                Some(Cobol60ClassKind::Numeric)
            } else if self.consume_any_word(&["ALPHABETIC", "A"]) {
                Some(Cobol60ClassKind::Alphabetic)
            } else {
                self.emit_syntax_error(
                    self.current_span(),
                    "expected `ALPHANUMERIC`, `NUMERIC`, or `ALPHABETIC` in `CLASS` clause",
                );
                None
            };
            if let Some(kind) = cls {
                Self::ensure_cobol60_spec(entry).class =
                    Some((kind, start.merge(self.current_span())));
            }
            true
        } else if self.consume_word("POINT") {
            let _ignored = self.consume_word("LOCATION");
            let _ignored = self.consume_word("IS");
            let direction = if self.consume_word("RIGHT") {
                Cobol60PointDirection::Right
            } else {
                let _ignored = self.consume_word("LEFT");
                Cobol60PointDirection::Left
            };
            let count = self.eat_u32_lit().unwrap_or(0);
            let unit = if self.consume_any_word(&["BITS", "BIT"]) {
                Cobol60PointUnit::Bits
            } else {
                let _ignored = self.consume_any_word(&["PLACES", "PLACE"]);
                Cobol60PointUnit::Places
            };
            Self::ensure_cobol60_spec(entry).point = Some(Cobol60PointClause {
                direction,
                count,
                unit,
                span: start.merge(self.current_span()),
            });
            true
        } else {
            self.try_parse_cobol60_sign_or_edit_clause(entry, start)
        }
    }

    /// Parses `SIGNED`, `ZERO SUPPRESS`, `CHECK PROTECT`, `FLOAT DOLLAR [SIGN]`, or `DOLLAR [SIGN]`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] receiving the parsed [`Cobol60ElementarySpec`] field.
    /// * `start` - Opening span of the clause.
    pub(super) fn try_parse_cobol60_sign_or_edit_clause(
        &mut self,
        entry: &mut DataEntry,
        start: SourceSpan,
    ) -> bool {
        if self.consume_word("SIGNED") {
            let spec = Self::ensure_cobol60_spec(entry);
            spec.sign = Cobol60SignPresence::Signed;
            spec.sign_span = Some(start);
            true
        } else if self.consume_word_pair("ZERO", "SUPPRESS") {
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::ZeroSuppress,
                start.merge(self.current_span()),
            ));
            true
        } else if self.consume_word_pair("CHECK", "PROTECT") {
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::CheckProtect,
                start.merge(self.current_span()),
            ));
            true
        } else if self.consume_word_pair("FLOAT", "DOLLAR") {
            let _ignored = self.consume_word("SIGN");
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::FloatDollarSign,
                start.merge(self.current_span()),
            ));
            true
        } else if self.consume_word("DOLLAR") {
            let _ignored = self.consume_word("SIGN");
            Self::ensure_cobol60_spec(entry).edit = Some((
                Cobol60EditKind::DollarSign,
                start.merge(self.current_span()),
            ));
            true
        } else {
            false
        }
    }

    /// Initializes `entry.flags.cobol60` if unset and returns a mutable reference to it.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`].
    pub(super) fn ensure_cobol60_spec(entry: &mut DataEntry) -> &mut Cobol60ElementarySpec {
        entry
            .flags
            .cobol60
            .get_or_insert_with(|| Box::new(Cobol60ElementarySpec::default()))
    }

    /// Returns `true` when positioned at the header of another `DATA DIVISION` section.
    #[must_use]
    pub(crate) fn starts_other_data_section(&self) -> bool {
        matches!(
            self.current_word(),
            Some(
                "FILE"
                    | "WORKING-STORAGE"
                    | "CONSTANT"
                    | "LOCAL-STORAGE"
                    | "LINKAGE"
                    | "REPORT"
                    | "SCREEN"
                    | "COMMUNICATION"
            )
        ) && self.peek_word_at(1, "SECTION")
    }
}

/// Checks if `w` starts an `FD`/`SD` sub-clause.
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
pub(super) fn is_fd_clause_keyword(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "EXTERNAL"
                | "GLOBAL"
                | "BLOCK"
                | "RECORD"
                | "RECORDING"
                | "LABEL"
                | "VALUE"
                | "DATA"
                | "LINAGE"
                | "REPORT"
                | "REPORTS"
                | "CODE-SET"
        )
    )
}

/// Counts expanded character positions in a raw `PICTURE` string (e.g. `X(479)` -> `479`, `XX` -> `2`).
///
/// # Arguments
///
/// * `pic` - Raw `PICTURE` string.
#[must_use]
pub(super) fn pic_display_char_count(pic: &str) -> u32 {
    let bytes = pic.as_bytes();
    let mut i = 0;
    let mut total = 0_u32;
    let mut prevcounted = false;
    while let Some(&b) = bytes.get(i) {
        if b == b'(' {
            let start = i + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
            if let Some(rep) = pic
                .get(start..end)
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|_| prevcounted)
            {
                total = total.saturating_sub(1).saturating_add(rep);
            }
            i = if bytes.get(end) == Some(&b')') {
                end + 1
            } else {
                end
            };
            prevcounted = false;
            continue;
        }
        prevcounted = !matches!(b, b'V' | b'v' | b'P' | b'p' | b'S' | b's');
        if prevcounted {
            total = total.saturating_add(1);
        }
        i += 1;
    }
    total
}

/// Checks if `w` starts a subsequent `DATA DIVISION` entry clause after `USAGE HANDLE`.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
pub(super) fn is_handle_stop_clause_word(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "VALUE"
                | "VALUES"
                | "OCCURS"
                | "PIC"
                | "PICTURE"
                | "REDEFINES"
                | "SYNCHRONIZED"
                | "SYNC"
                | "JUSTIFIED"
                | "JUST"
                | "BLANK"
                | "SIGN"
                | "EXTERNAL"
                | "GLOBAL"
                | "TYPEDEF"
                | "BASED"
                | "VOLATILE"
        )
    )
}

/// Checks if `w` begins any Data Division clause (used to detect unnamed `FILLER` entries).
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
pub(super) fn is_data_clause_starter(w: Option<&str>) -> bool {
    is_non_value_clause_starter(w) || matches!(w, Some("VALUE" | "VALUES"))
}

/// Checks if `w` starts a new `DataEntry` clause that terminates a `VALUE` literal list.
///
/// # Arguments
///
/// * `w` - Current uppercase word.
#[must_use]
pub(super) fn is_non_value_clause_starter(w: Option<&str>) -> bool {
    is_bare_usage_keyword(w)
        || matches!(
            w,
            Some(
                "REDEFINES"
                    | "RENAMES"
                    | "PIC"
                    | "PICTURE"
                    | "USAGE"
                    | "SIGN"
                    | "LEADING"
                    | "TRAILING"
                    | "OCCURS"
                    | "SYNCHRONIZED"
                    | "SYNC"
                    | "JUSTIFIED"
                    | "JUST"
                    | "BLANK"
                    | "EXTERNAL"
                    | "EXTERNAL-FORM"
                    | "IDENTIFIED"
                    | "ALIGNED"
                    | "CLASS"
                    | "GLOBAL"
                    | "BASED"
                    | "PROPERTY"
                    | "VOLATILE"
                    | "ANY"
                    | "DYNAMIC"
                    | "TYPEDEF"
                    | "TYPE"
                    | "SAME"
                    | "CONSTANT"
                    | "SPECIAL-NAMES"
                    | "VALIDATE-STATUS"
                    | "DESTINATION"
                    | "VALID"
                    | "INVALID"
                    | "PRESENT"
                    | "DEFAULT"
            )
        )
}

impl Parser<'_> {
    /// Consumes ACUCOBOL CGI `EXTERNAL-FORM` / `IDENTIFIED [BY]` or ISO `ALIGNED` clauses.
    ///
    /// # Arguments
    ///
    /// * `ext_form` - Mutable [`ExternalFormPresence`] state for the active `DataEntry`.
    pub(super) fn consume_cgi_or_alignment_clause(
        &mut self,
        ext_form: &mut ExternalFormPresence,
    ) -> bool {
        if self.at_word("EXTERNAL-FORM") {
            let ef_sp = self.current_span();
            self.advance();
            *ext_form = ExternalFormPresence::Present;
            self.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                coblang_diag::WarningGroup::Unfinished,
                Some(ef_sp),
                String::from("EXTERNAL-FORM is not implemented"),
            ));
            true
        } else if self.at_word("IDENTIFIED") {
            let id_sp = self.current_span();
            self.advance();
            let _ignored = self.consume_word("BY");
            let _ignored = self.parse_value_atom();
            if *ext_form == ExternalFormPresence::Absent {
                self.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    coblang_diag::WarningGroup::Unfinished,
                    Some(id_sp),
                    String::from("EXTERNAL-FORM (IDENTIFIED BY) is not implemented"),
                ));
            }
            true
        } else {
            self.consume_word("ALIGNED")
        }
    }

    /// Checks whether the cursor sits at `[IS | ARE] {VALID | INVALID}` following a `VALUE` range.
    #[must_use]
    pub(super) fn at_level88_validate_suffix(&self) -> bool {
        matches!(self.current_word(), Some("IS" | "ARE"))
            && (self.peek_word_at(1, "VALID") || self.peek_word_at(1, "INVALID"))
    }

    /// Parses ISO Data Division `VALIDATE` clauses (`DESTINATION`, `DEFAULT`, `PRESENT WHEN`,
    /// `CLASS`, `VALID [WHEN]`, `INVALID [WHEN]`, and `VALIDATE-STATUS`) onto `entry.flags.validation`.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_data_validation_clause(
        &mut self,
        entry: &mut DataEntry,
    ) -> Result<bool> {
        let clause_sp = self.current_span();
        let matched = self.try_parse_data_validation_clause_inner(entry)?;
        if matched {
            self.check_era_feature(
                coblang_diag::FeatureRuleKey::ValidateStatement,
                "VALIDATE data-description clause",
                clause_sp,
            );
        }
        Ok(matched)
    }

    /// Parses one Data Division `VALIDATE` clause without era-gate emission.
    ///
    /// # Arguments
    ///
    /// * `entry` - Mutable [`DataEntry`] being populated.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn try_parse_data_validation_clause_inner(
        &mut self,
        entry: &mut DataEntry,
    ) -> Result<bool> {
        use crate::ast::data_div::{Validate88Role, ValidateDefaultSpec};

        let _ignored = self.consume_word("ERROR");
        if self.consume_word("CLASS") {
            let _ignored = self.consume_word("IS");
            let _ignored = self.eat_word();
            return Ok(true);
        }
        if self.consume_word("DESTINATION") {
            let _ignored = self.consume_word("IS");
            let mut parsed_targets = Vec::new();
            while !self.at_end_or_period() && !is_data_clause_starter(self.current_word()) {
                let Some(_) = self.current_word() else {
                    break;
                };
                let dref = self.parse_data_ref()?;
                let mut path = Vec::with_capacity(1 + dref.name.qualifiers.len());
                path.push(dref.name.base);
                path.extend_from_slice(&dref.name.qualifiers);
                let explicit_ref = if !dref.subscripts.is_empty() || dref.refmod.is_some() {
                    Some(dref)
                } else {
                    None
                };
                parsed_targets.push((path, explicit_ref));
            }
            let v = ensure_validation_spec(entry);
            for (path, explicit_ref) in parsed_targets {
                v.destinations.push(path);
                v.destination_refs.push(explicit_ref);
            }
            return Ok(true);
        }
        if self.consume_word("DEFAULT") {
            let _ignored = self.consume_word("IS");
            let spec = if self.consume_word("NONE") {
                ValidateDefaultSpec::NoneSpec
            } else if matches!(
                self.current_word(),
                Some("PROCEDURE" | "IDENTIFICATION" | "ENVIRONMENT" | "DATA")
            ) {
                let bad_sp = self.current_span();
                let bad_kw = self.current_word().unwrap_or("PROCEDURE").to_owned();
                self.emit_syntax_error(bad_sp, &format!("syntax error, unexpected {bad_kw}"));
                self.emit_optional_period_warning(bad_sp);
                self.advance();
                ValidateDefaultSpec::NoneSpec
            } else if let Some(atom) = self.parse_value_atom()? {
                ValidateDefaultSpec::Atom(atom)
            } else {
                ValidateDefaultSpec::NoneSpec
            };
            ensure_validation_spec(entry).default_value = Some(spec);
            return Ok(true);
        }
        if self.consume_word("PRESENT") {
            let _ignored = self.consume_word("WHEN");
            let cond = self.parse_condition()?;
            ensure_validation_spec(entry).present_when = Some(Box::new(cond));
            return Ok(true);
        }
        if self.consume_word("VALID") {
            if self.consume_word("WHEN") {
                let _ignored = self.parse_condition()?;
            }
            ensure_validation_spec(entry).cond88_role = Some(Validate88Role::Valid);
            return Ok(true);
        }
        if self.consume_word("INVALID") {
            if entry.level == LevelNumber::Condition88 && !self.at_word("WHEN") {
                ensure_validation_spec(entry).cond88_role = Some(Validate88Role::Invalid);
            } else {
                let _ignored = self.consume_word("WHEN");
                let cond = self.parse_condition()?;
                ensure_validation_spec(entry).invalid_when = Some(Box::new(cond));
            }
            return Ok(true);
        }
        if self.consume_word("VALIDATE-STATUS") {
            let clause = self.parse_validate_status_clause()?;
            ensure_validation_spec(entry).status_clauses.push(clause);
            return Ok(true);
        }
        Ok(false)
    }

    /// Parses the body of a `VALIDATE-STATUS [IS] ...` clause after `VALIDATE-STATUS` has been consumed.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(super) fn parse_validate_status_clause(
        &mut self,
    ) -> Result<crate::ast::data_div::ValidateStatusClause> {
        use crate::ast::data_div::{ValidateStageFilter, ValidateStatusClause};

        let _ignored = self.consume_word("IS");
        let saved = self.pos;
        let atom_opt = self.parse_value_atom()?;
        if let Some(err_val) = atom_opt
            && self.consume_word("WHEN")
        {
            let _ignored = self.consume_word("NO");
            let _ignored = self.consume_word("ERROR");
            let stage = if self.consume_word("ON") {
                if self.consume_word("FORMAT") {
                    ValidateStageFilter::Format
                } else if self.consume_word("CONTENT") {
                    ValidateStageFilter::Content
                } else if self.consume_word("RELATION") {
                    ValidateStageFilter::Relation
                } else {
                    let _ignored = self.consume_word("ALL");
                    ValidateStageFilter::All
                }
            } else {
                ValidateStageFilter::All
            };
            let _ignored = self.consume_any_word(&["TO", "INTO", "FOR"]);
            let target = self.parse_simple_qualified_syms();
            Ok(ValidateStatusClause {
                target,
                error_value: Some(err_val),
                stage,
            })
        } else {
            self.pos = saved;
            let target = self.parse_simple_qualified_syms();
            Ok(ValidateStatusClause {
                target,
                error_value: None,
                stage: ValidateStageFilter::All,
            })
        }
    }
}

/// Lazily initializes and returns a mutable reference to `entry.flags.validation`.
///
/// # Arguments
///
/// * `entry` - Mutable [`DataEntry`] receiving validation metadata.
pub(super) fn ensure_validation_spec(
    entry: &mut DataEntry,
) -> &mut crate::ast::data_div::DataValidationSpec {
    entry
        .flags
        .validation
        .get_or_insert_with(|| Box::new(crate::ast::data_div::DataValidationSpec::default()))
}

/// Returns `true` when `pic` is an ISO COBOL `PIC 1` boolean bit picture string.
///
/// # Arguments
///
/// * `pic` - Canonical uppercase `PICTURE` string.
#[must_use]
pub(super) fn is_boolean_bit_pic(pic: &str) -> bool {
    pic.contains('1')
        && pic
            .bytes()
            .all(|b| matches!(b, b'1' | b'(' | b')' | b'0'..=b'9'))
}

impl FdEntryClauseAccum {
    /// Creates an empty [`FdEntryClauseAccum`] with default internal/local linkage.
    pub(super) fn new() -> Self {
        Self {
            external: ExternalLinkage::Internal,
            global: GlobalVisibility::Local,
            record_size: None,
            linage: None,
            reports: Vec::new(),
            report_spans: Vec::new(),
            label_records_span: None,
            data_records_span: None,
            record_clause_span: None,
            code_set: None,
            syntax_meta: FdSyntaxMeta::default(),
            emitted_eof_err: false,
        }
    }
}

impl ConstExprScanState {
    /// Constructs a fresh [`ConstExprScanState`] expecting an initial operand at depth `0`.
    pub(super) const fn new() -> Self {
        Self {
            paren_depth: 0,
            expect_operand: true,
            had_err: false,
        }
    }

    /// Diagnoses unclosed parentheses at the end of a constant expression and returns whether any error occurred.
    ///
    /// # Arguments
    ///
    /// * `parser` - Enclosing [`Parser`] receiving any unclosed-parenthesis error.
    /// * `span` - Opening span of the constant value clause.
    pub(super) fn finish_and_has_error(
        &mut self,
        parser: &mut Parser<'_>,
        span: SourceSpan,
    ) -> bool {
        if self.paren_depth > 0 && !self.had_err {
            parser.emit_syntax_error(span, "missing right parenthesis");
            self.had_err = true;
        }
        self.had_err
    }
}

/// Appends a single non-range [`ValueAtom`] onto `values`.
///
/// # Arguments
///
/// * `values` - Output [`ValueRange`] vector.
/// * `low` - Single [`ValueAtom`] to append.
/// * `span` - Source span of `low`.
pub(super) fn push_const_value_atom(
    values: &mut Vec<ValueRange>,
    low: ValueAtom,
    span: SourceSpan,
) {
    values.push(ValueRange {
        low,
        high: None,
        span,
    });
}

/// Appends an unsigned decimal magnitude [`ValueAtom::Decimal`] onto `values`.
///
/// # Arguments
///
/// * `values` - Output [`ValueRange`] vector.
/// * `digits` - Unscaled decimal digit [`SymbolId`].
/// * `scale` - Fractional decimal [`coblang_common::ScaleFactor`].
/// * `span` - Source span of the literal.
pub(super) fn push_unsigned_const_decimal(
    values: &mut Vec<ValueRange>,
    digits: SymbolId,
    scale: coblang_common::ScaleFactor,
    span: SourceSpan,
) {
    push_const_value_atom(
        values,
        ValueAtom::Decimal {
            digits,
            scale,
            sign: crate::token::LiteralSign::Unsigned,
        },
        span,
    );
}

/// Wraps `values` into a [`ValueClause`] without a `WHEN SET TO FALSE` branch.
///
/// # Arguments
///
/// * `values` - Tokenized [`ValueRange`] entries.
/// * `span` - Enclosing [`SourceSpan`] of the `VALUE` clause.
#[must_use]
pub(super) const fn build_const_value_clause(
    values: Vec<ValueRange>,
    span: SourceSpan,
) -> ValueClause {
    ValueClause {
        values,
        false_value: None,
        span,
    }
}

/// Computes the character or byte unit length of a string literal operand in `LENGTH OF` / `BYTE-LENGTH OF`.
///
/// # Arguments
///
/// * `bytes` - Decoded literal byte slice.
/// * `prefix` - Literal [`crate::token::StringPrefix`].
/// * `is_byte_len` - `true` for `BYTE-LENGTH OF`, `false` for `LENGTH OF` / `SIZE OF`.
#[must_use]
pub(super) const fn compute_const_string_unit_len(
    bytes: &[u8],
    prefix: crate::token::StringPrefix,
    is_byte_len: bool,
) -> usize {
    let byte_count = bytes.len();
    if !is_byte_len
        && matches!(
            prefix,
            crate::token::StringPrefix::NationalN | crate::token::StringPrefix::NationalHexNX
        )
    {
        byte_count / 2
    } else {
        byte_count
    }
}
