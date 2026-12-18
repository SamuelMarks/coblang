//! Parser for the ANSI Communications Module (`COMMUNICATION SECTION`).

use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::FeatureRuleKey;

use crate::ast::{
    BlankWhenZeroMode, CommAdvancingAst, CommAdvancingSide, CommAdvancingTargetAst,
    CommDescriptionAst, CommDirectionAst, CommEndpointMode, CommInitialPresence, CommReceiveUnit,
    CommReplaceLineMode, CommSendIndicatorAst, CommStmtAst, CommToggleAction, DataClauseCounts,
    DataEntry, DataEntryName, DataRef, JustificationMode, OccursClause, OccursSyntaxMeta,
    OccursUpperBound, Stmt, StorageLinkageFlags, SyncAlignment,
};
use crate::parser::Parser;

/// Fixed `PICTURE` specifications for the 11 ANSI `CD ... FOR INPUT` fields (`87` bytes total).
const INPUT_CD_PICS: [&str; 11] = [
    "X(12)", "X(12)", "X(12)", "X(12)", "9(6)", "9(8)", "X(12)", "9(4)", "X(1)", "X(2)", "9(6)",
];

/// Fixed `PICTURE` specifications for the 6 ANSI `CD ... FOR I-O` fields (`33` bytes total).
const IO_CD_PICS: [&str; 6] = ["9(6)", "9(8)", "X(12)", "9(4)", "X(1)", "X(2)"];

/// Parsed `CD ... FOR OUTPUT` clause accumulators.
#[derive(Default)]
struct OutputCdParsed {
    /// `DESTINATION COUNT IS` field symbol and span.
    dest_count: Option<(SymbolId, SourceSpan)>,
    /// `TEXT LENGTH IS` field symbol and span.
    text_length: Option<(SymbolId, SourceSpan)>,
    /// `STATUS KEY IS` field symbol and span.
    status_key: Option<(SymbolId, SourceSpan)>,
    /// `ERROR KEY IS` field symbol and span.
    error_key: Option<(SymbolId, SourceSpan)>,
    /// `[SYMBOLIC] DESTINATION IS` field symbol and span.
    symbolic_dest: Option<(SymbolId, SourceSpan)>,
    /// Optional `(occurs_times, indexed_by_syms, span)` from `DESTINATION TABLE OCCURS`.
    dest_table: Option<(u32, Vec<SymbolId>, SourceSpan)>,
}

impl Parser<'_> {
    /// Parses `COMMUNICATION SECTION.` entries (`CD ...` headers and trailing `01`..`88` overlay records).
    ///
    /// # Arguments
    ///
    /// * `out` - Accumulator receiving parsed [`CommDescriptionAst`] descriptors.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_communication_section(
        &mut self,
        out: &mut Vec<CommDescriptionAst>,
    ) -> Result<()> {
        while !self.at_eof()
            && !self.starts_after_data_division()
            && !self.starts_other_data_section()
        {
            if self.at_word("CD") {
                let cd_entry = self.parse_single_cd_entry()?;
                out.push(cd_entry);
            } else if let Some((level, start_span)) = self.eat_level_number() {
                let entry = self.parse_single_data_entry(level, start_span)?;
                if let Some(last_cd) = out.last_mut() {
                    last_cd.record_entries.push(entry);
                }
            } else {
                self.consume_to_period();
            }
        }
        Ok(())
    }

    /// Parses one `CD cd-name [FOR] [INITIAL] {INPUT | OUTPUT | I-O} ... .` entry.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    fn parse_single_cd_entry(&mut self) -> Result<CommDescriptionAst> {
        let start = self.current_span();
        self.advance();
        self.check_era_feature(FeatureRuleKey::CommunicationSection, "CD", start);
        let (cd_name, cd_span) = if let Some((sym, sp, _)) = self.eat_word() {
            let _ignored = self.declared_data_names.insert(sym);
            (sym, sp)
        } else {
            (self.interner.intern("__MISSING_CD")?, start)
        };
        let _ignored = self.consume_word("FOR");
        let initial = if self.consume_word("INITIAL") {
            CommInitialPresence::Initial
        } else {
            CommInitialPresence::Standard
        };

        let mut synthesized = vec![make_synthesized_group_entry(
            1,
            DataEntryName::Named(cd_name),
            None,
            start.merge(cd_span),
        )];
        let direction = if self.consume_word("OUTPUT") {
            let occurs = self.parse_cd_output_clauses(cd_span, &mut synthesized)?;
            CommDirectionAst::Output {
                dest_occurs: occurs,
            }
        } else if self.consume_word("I-O") {
            self.parse_cd_io_clauses(cd_span, &mut synthesized)?;
            CommDirectionAst::Io { initial }
        } else {
            let _ignored = self.consume_word("INPUT");
            self.parse_cd_input_clauses(cd_span, &mut synthesized)?;
            CommDirectionAst::Input { initial }
        };
        let end_sp = self.current_span();
        let _ignored = self.consume_period();
        Ok(CommDescriptionAst {
            cd_name,
            direction,
            synthesized_cd_entries: synthesized,
            record_entries: Vec::new(),
            span: start.merge(end_sp),
        })
    }

    /// Parses `CD ... FOR INPUT` named or positional 11-field clauses and appends `02` entries.
    ///
    /// # Arguments
    ///
    /// * `fallback_span` - Span used for omitted `FILLER` subfields.
    /// * `out` - Entry list starting with `01 <cd-name>`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning errors.
    fn parse_cd_input_clauses(
        &mut self,
        fallback_span: SourceSpan,
        out: &mut Vec<DataEntry>,
    ) -> Result<()> {
        let mut slots: [Option<(SymbolId, SourceSpan)>; 11] = [None; 11];
        if !self.at_end_or_period() && !is_input_cd_clause_starter(self.current_word()) {
            for slot in &mut slots {
                if self.at_end_or_period() {
                    break;
                }
                *slot = self.eat_cd_field_name();
            }
        } else {
            while !self.at_end_or_period() {
                if let Some(slot) = self.consume_input_cd_clause_slot(&mut slots) {
                    *slot = self.eat_cd_field_name();
                } else {
                    self.advance();
                }
            }
        }
        self.consume_to_period_without_eating();
        for (pic_lit, slot) in INPUT_CD_PICS.into_iter().zip(slots) {
            out.push(self.make_cd_elementary_entry(2, slot, pic_lit, fallback_span)?);
        }
        Ok(())
    }

    /// Matches one `CD ... FOR INPUT` clause header and returns a mutable reference to its slot in `slots`.
    ///
    /// # Arguments
    ///
    /// * `slots` - 11-element `CD ... FOR INPUT` field slot array.
    fn consume_input_cd_clause_slot<'s>(
        &mut self,
        slots: &'s mut [Option<(SymbolId, SourceSpan)>; 11],
    ) -> Option<&'s mut Option<(SymbolId, SourceSpan)>> {
        let [s0, s1, s2, s3, s4, s5, s6, s7, s8, s9, s10] = slots;
        let _ignored = self.consume_word("SYMBOLIC");
        let slot_opt = if self.consume_word("QUEUE") {
            Some(s0)
        } else if self.consume_word("SUB-QUEUE-1") {
            Some(s1)
        } else if self.consume_word("SUB-QUEUE-2") {
            Some(s2)
        } else if self.consume_word("SUB-QUEUE-3") {
            Some(s3)
        } else if self.consume_word("SOURCE") {
            Some(s6)
        } else if self.consume_word("MESSAGE") {
            if self.consume_word("DATE") {
                Some(s4)
            } else if self.consume_word("TIME") {
                Some(s5)
            } else if self.consume_word("COUNT") {
                Some(s10)
            } else {
                None
            }
        } else if self.consume_word("DATE") {
            Some(s4)
        } else if self.consume_word("TIME") {
            Some(s5)
        } else if self.consume_word_pair("TEXT", "LENGTH") {
            Some(s7)
        } else if self.consume_word_pair("END", "KEY") {
            Some(s8)
        } else if self.consume_word_pair("STATUS", "KEY") {
            Some(s9)
        } else if self.consume_word("COUNT") {
            Some(s10)
        } else {
            None
        };
        if slot_opt.is_some() {
            let _ignored = self.consume_word("IS");
        }
        slot_opt
    }

    /// Parses `CD ... FOR OUTPUT` clauses, appends synthesized entries, and returns `dest_occurs`.
    ///
    /// # Arguments
    ///
    /// * `fallback_span` - Span used for omitted `FILLER` subfields.
    /// * `out` - Entry list starting with `01 <cd-name>`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning errors.
    fn parse_cd_output_clauses(
        &mut self,
        fallback_span: SourceSpan,
        out: &mut Vec<DataEntry>,
    ) -> Result<u32> {
        let mut parsed = OutputCdParsed::default();
        while !self.at_end_or_period() {
            if self.consume_word_pair("DESTINATION", "COUNT") {
                let _ignored = self.consume_word("IS");
                parsed.dest_count = self.eat_cd_field_name();
            } else if self.consume_word_pair("TEXT", "LENGTH") {
                let _ignored = self.consume_word("IS");
                parsed.text_length = self.eat_cd_field_name();
            } else if self.consume_word_pair("STATUS", "KEY") {
                let _ignored = self.consume_word("IS");
                parsed.status_key = self.eat_cd_field_name();
            } else if self.consume_word_pair("ERROR", "KEY") {
                let _ignored = self.consume_word("IS");
                parsed.error_key = self.eat_cd_field_name();
            } else if self.consume_word_pair("DESTINATION", "TABLE") {
                parsed.dest_table = Some(self.parse_cd_dest_table_occurs());
            } else if self.consume_word_pair("SYMBOLIC", "DESTINATION")
                || self.consume_word("DESTINATION")
            {
                let _ignored = self.consume_word("IS");
                parsed.symbolic_dest = self.eat_cd_field_name();
            } else {
                self.advance();
            }
        }
        let pic_9_4 = self.interner.intern("9(4)")?;
        out.push(Self::build_cd_elementary_entry(
            2,
            parsed.dest_count,
            pic_9_4,
            fallback_span,
        ));
        out.push(Self::build_cd_elementary_entry(
            2,
            parsed.text_length,
            pic_9_4,
            fallback_span,
        ));
        out.push(self.make_cd_elementary_entry(2, parsed.status_key, "X(2)", fallback_span)?);
        if let Some((times, indexed_by, sp)) = parsed.dest_table {
            let occ = OccursClause {
                min: times,
                max: OccursUpperBound::Bounded(times),
                depending_on: None,
                keys: Vec::new(),
                indexed_by,
                meta: OccursSyntaxMeta::default(),
                span: sp,
            };
            out.push(make_synthesized_group_entry(
                2,
                DataEntryName::Filler,
                Some(occ),
                sp,
            ));
            out.push(self.make_cd_elementary_entry(3, parsed.error_key, "X(1)", fallback_span)?);
            out.push(self.make_cd_elementary_entry(
                3,
                parsed.symbolic_dest,
                "X(12)",
                fallback_span,
            )?);
            Ok(times.max(1))
        } else {
            out.push(self.make_cd_elementary_entry(2, parsed.error_key, "X(1)", fallback_span)?);
            out.push(self.make_cd_elementary_entry(
                2,
                parsed.symbolic_dest,
                "X(12)",
                fallback_span,
            )?);
            Ok(1)
        }
    }

    /// Parses `OCCURS n [TIMES] [INDEXED [BY] idx-1 ...]` inside `DESTINATION TABLE`.
    fn parse_cd_dest_table_occurs(&mut self) -> (u32, Vec<SymbolId>, SourceSpan) {
        let sp = self.current_span();
        let _ignored = self.consume_word("OCCURS");
        let count = self.eat_u32_lit().map_or(1, |v| v.max(1));
        let _ignored = self.consume_word("TIMES");
        let mut indexed_by = Vec::new();
        if self.consume_word("INDEXED") {
            let _ignored = self.consume_word("BY");
            while !self.at_end_or_period() && !is_output_cd_clause_starter(self.current_word()) {
                let Some((idx_sym, _, _)) = self.eat_word() else {
                    break;
                };
                let _ignored = self.declared_data_names.insert(idx_sym);
                indexed_by.push(idx_sym);
            }
        }
        (count, indexed_by, sp)
    }

    /// Parses `CD ... FOR I-O` named or positional 6-field clauses and appends `02` entries.
    ///
    /// # Arguments
    ///
    /// * `fallback_span` - Span used for omitted `FILLER` subfields.
    /// * `out` - Entry list starting with `01 <cd-name>`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning errors.
    fn parse_cd_io_clauses(
        &mut self,
        fallback_span: SourceSpan,
        out: &mut Vec<DataEntry>,
    ) -> Result<()> {
        let mut slots: [Option<(SymbolId, SourceSpan)>; 6] = [None; 6];
        if !self.at_end_or_period() && !is_io_cd_clause_starter(self.current_word()) {
            for slot in &mut slots {
                if self.at_end_or_period() {
                    break;
                }
                *slot = self.eat_cd_field_name();
            }
        } else {
            while !self.at_end_or_period() {
                let [s0, s1, s2, s3, s4, s5] = &mut slots;
                let _ignored = self.consume_word("SYMBOLIC");
                let slot_opt = if self.consume_word_pair("MESSAGE", "DATE")
                    || self.consume_word("DATE")
                {
                    Some(s0)
                } else if self.consume_word_pair("MESSAGE", "TIME") || self.consume_word("TIME") {
                    Some(s1)
                } else if self.consume_word("TERMINAL") {
                    Some(s2)
                } else if self.consume_word_pair("TEXT", "LENGTH") {
                    Some(s3)
                } else if self.consume_word_pair("END", "KEY") {
                    Some(s4)
                } else if self.consume_word_pair("STATUS", "KEY") {
                    Some(s5)
                } else {
                    None
                };
                if let Some(slot) = slot_opt {
                    let _ignored = self.consume_word("IS");
                    *slot = self.eat_cd_field_name();
                } else {
                    self.advance();
                }
            }
        }
        for (pic_lit, slot) in IO_CD_PICS.into_iter().zip(slots) {
            out.push(self.make_cd_elementary_entry(2, slot, pic_lit, fallback_span)?);
        }
        Ok(())
    }

    /// Consumes a `CD` subfield identifier (`FILLER` returns `None`; user names register in `declared_data_names`).
    fn eat_cd_field_name(&mut self) -> Option<(SymbolId, SourceSpan)> {
        self.skip_separators();
        if self.consume_word("FILLER") {
            return None;
        }
        let (sym, sp, _) = self.eat_word()?;
        let _ignored = self.declared_data_names.insert(sym);
        Some((sym, sp))
    }

    /// Advances to `.` or EOF without consuming the terminating period.
    fn consume_to_period_without_eating(&mut self) {
        while !self.at_end_or_period() {
            self.advance();
        }
    }

    /// Builds a synthesized elementary `DataEntry` for a `CD` subfield with `PIC <pic_lit>`.
    ///
    /// # Arguments
    ///
    /// * `level` - Hierarchy level (`2` or `3`).
    /// * `named` - Optional `(sym, span)` (`None` produces `FILLER`).
    /// * `pic_lit` - Canonical `PICTURE` string (e.g. `"X(12)"`, `"9(4)"`).
    /// * `fallback_span` - Span used when `named` is `None`.
    ///
    /// # Errors
    ///
    /// Propagates symbol interning errors.
    fn make_cd_elementary_entry(
        &mut self,
        level: u8,
        named: Option<(SymbolId, SourceSpan)>,
        pic_lit: &str,
        fallback_span: SourceSpan,
    ) -> Result<DataEntry> {
        let pic_sym = self.interner.intern(pic_lit)?;
        Ok(Self::build_cd_elementary_entry(
            level,
            named,
            pic_sym,
            fallback_span,
        ))
    }

    /// Builds a synthesized elementary `DataEntry` for a `CD` subfield with an already-interned `pic_sym`.
    ///
    /// # Arguments
    ///
    /// * `level` - Hierarchy level (`2` or `3`).
    /// * `named` - Optional `(sym, span)` (`None` produces `FILLER`).
    /// * `pic_sym` - Already-interned `PICTURE` [`SymbolId`].
    /// * `fallback_span` - Span used when `named` is `None`.
    #[must_use]
    fn build_cd_elementary_entry(
        level: u8,
        named: Option<(SymbolId, SourceSpan)>,
        pic_sym: SymbolId,
        fallback_span: SourceSpan,
    ) -> DataEntry {
        let (name, span) = match named {
            Some((sym, sp)) => (DataEntryName::Named(sym), sp),
            None => (DataEntryName::Filler, fallback_span),
        };
        DataEntry {
            level: LevelNumber::Hierarchy(level),
            name,
            redefines: None,
            renames: None,
            picture: Some((pic_sym, span)),
            usage: None,
            sign: None,
            occurs: None,
            sync: SyncAlignment::Unsynchronized,
            justified: JustificationMode::StandardLeft,
            blank_when_zero: BlankWhenZeroMode::Normal,
            value: None,
            flags: StorageLinkageFlags::default(),
            clause_counts: DataClauseCounts {
                pic_count: 1,
                ..DataClauseCounts::default()
            },
            span,
        }
    }

    /// Parses `ENABLE` or `DISABLE` `{INPUT [TERMINAL] | I-O TERMINAL | OUTPUT} cd-name [[WITH] KEY expr]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `ENABLE` or `DISABLE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_comm_enable_disable_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        let is_enable = self.at_word("ENABLE");
        let verb_label = if is_enable { "ENABLE" } else { "DISABLE" };
        self.advance();
        self.check_era_feature(FeatureRuleKey::CommunicationSection, verb_label, start);
        let action = if is_enable {
            CommToggleAction::Enable
        } else {
            CommToggleAction::Disable
        };
        let mode = if self.consume_word("OUTPUT") {
            CommEndpointMode::OutputDestination
        } else if self.consume_word("I-O") {
            let _ignored = self.consume_word("TERMINAL");
            CommEndpointMode::IoTerminal
        } else {
            let _ignored = self.consume_word("INPUT");
            if self.consume_word("TERMINAL") {
                CommEndpointMode::InputTerminal
            } else {
                CommEndpointMode::InputQueue
            }
        };
        let cd_ref = self.parse_data_ref()?;
        let _ignored = self.consume_word("WITH");
        let key = if self.consume_word("KEY") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(Stmt::Comm(Box::new(CommStmtAst::EnableDisable {
            action,
            mode,
            cd_ref,
            key,
            span: start.merge(self.current_span()),
        })))
    }

    /// Parses `PURGE cd-name`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `PURGE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_comm_purge_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.check_era_feature(FeatureRuleKey::CommunicationSection, "PURGE", start);
        let cd_ref = self.parse_data_ref()?;
        Ok(Stmt::Comm(Box::new(CommStmtAst::Purge {
            cd_ref,
            span: start.merge(self.current_span()),
        })))
    }

    /// Parses `RECEIVE cd-name {MESSAGE | SEGMENT} INTO id [NO DATA ...] [WITH DATA ...] [END-RECEIVE]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `RECEIVE`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_comm_receive_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.check_era_feature(FeatureRuleKey::CommunicationSection, "RECEIVE", start);
        let cd_ref = self.parse_data_ref()?;
        let unit = if self.consume_word("SEGMENT") {
            CommReceiveUnit::Segment
        } else {
            let _ignored = self.consume_word("MESSAGE");
            CommReceiveUnit::Message
        };
        let _ignored = self.consume_word("INTO");
        let into = self.parse_data_ref()?;
        let mut no_data = Vec::new();
        let mut with_data = Vec::new();
        while (self.at_word("NO") && self.peek_word_str_at(1) == Some("DATA"))
            || (self.at_word("WITH") && self.peek_word_str_at(1) == Some("DATA"))
        {
            let is_no = self.at_word("NO");
            self.advance();
            self.advance();
            let dst = if is_no { &mut no_data } else { &mut with_data };
            while !self.at_comm_receive_branch_end() {
                let Some(inner) = self.parse_one_stmt()? else {
                    break;
                };
                dst.push(inner);
            }
        }
        let _ignored = self.consume_scope_terminator("END-RECEIVE");
        Ok(Stmt::Comm(Box::new(CommStmtAst::Receive {
            cd_ref,
            unit,
            into,
            no_data,
            with_data,
            span: start.merge(self.current_span()),
        })))
    }

    /// Returns `true` when positioned at a `RECEIVE ... NO DATA / WITH DATA` branch delimiter.
    #[must_use]
    fn at_comm_receive_branch_end(&self) -> bool {
        self.at_end_or_period()
            || self.at_word("END-RECEIVE")
            || (self.at_word("NO") && self.peek_word_str_at(1) == Some("DATA"))
            || (self.at_word("WITH") && self.peek_word_str_at(1) == Some("DATA"))
            || matches!(self.current_word(), Some("ELSE" | "WHEN"))
    }

    /// Parses `SEND cd-name [FROM expr] [WITH ...] [{BEFORE | AFTER} ...] [REPLACING LINE] [END-SEND]`.
    ///
    /// # Arguments
    ///
    /// * `start` - Opening span of `SEND`.
    ///
    /// # Errors
    ///
    /// Propagates parser step/recursion budget and symbol interning errors.
    pub(crate) fn parse_comm_send_stmt(&mut self, start: SourceSpan) -> Result<Stmt> {
        self.advance();
        self.check_era_feature(FeatureRuleKey::CommunicationSection, "SEND", start);
        let cd_ref = self.parse_data_ref()?;
        let mut from = None;
        let mut indicator = CommSendIndicatorAst::None;
        let mut advancing = None;
        let mut replacing_line = CommReplaceLineMode::Normal;
        while !self.at_end_or_period() {
            if self.consume_word("FROM") {
                from = Some(self.parse_expr()?);
            } else if self.consume_word("WITH") {
                indicator = if self.consume_word("ESI") {
                    CommSendIndicatorAst::Esi
                } else if self.consume_word("EMI") {
                    CommSendIndicatorAst::Emi
                } else if self.consume_word("EGI") {
                    CommSendIndicatorAst::Egi
                } else {
                    CommSendIndicatorAst::Dynamic(self.parse_expr()?)
                };
            } else if self.at_word("BEFORE") || self.at_word("AFTER") {
                let side = if self.consume_word("BEFORE") {
                    CommAdvancingSide::Before
                } else {
                    self.advance();
                    CommAdvancingSide::After
                };
                let _ignored = self.consume_word("ADVANCING");
                let target = if self.consume_word("PAGE") {
                    CommAdvancingTargetAst::Page
                } else {
                    let expr = self.parse_expr()?;
                    let _ignored = self.consume_any_word(&["LINE", "LINES"]);
                    CommAdvancingTargetAst::Lines(expr)
                };
                advancing = Some(Box::new(CommAdvancingAst { side, target }));
            } else if self.consume_word("REPLACING") {
                let _ignored = self.consume_word("LINE");
                replacing_line = CommReplaceLineMode::ReplacingLine;
            } else {
                break;
            }
        }
        let _ignored = self.consume_word("END-SEND");
        Ok(Stmt::Comm(Box::new(CommStmtAst::Send {
            cd_ref,
            from,
            indicator: Box::new(indicator),
            advancing,
            replacing_line,
            span: start.merge(self.current_span()),
        })))
    }

    /// Builds `Stmt::Comm(CommStmtAst::AcceptCount)` for `ACCEPT cd-name [MESSAGE] COUNT`.
    ///
    /// # Arguments
    ///
    /// * `cd_ref` - Parsed `CD` reference following `ACCEPT`.
    /// * `start` - Opening span of `ACCEPT`.
    #[must_use]
    pub(crate) fn finish_comm_accept_count_stmt(
        &mut self,
        cd_ref: DataRef,
        start: SourceSpan,
    ) -> Stmt {
        self.check_era_feature(FeatureRuleKey::CommunicationSection, "ACCEPT COUNT", start);
        Stmt::Comm(Box::new(CommStmtAst::AcceptCount {
            cd_ref,
            span: start.merge(self.current_span()),
        }))
    }
}

/// Constructs a synthesized group `DataEntry` (`01 <cd-name>` or `02 FILLER OCCURS ...`).
///
/// # Arguments
///
/// * `level` - Hierarchy level (`1` or `2`).
/// * `name` - Group entry name (`Named(cd_name)` or `Filler`).
/// * `occurs` - Optional `OCCURS` clause (`DESTINATION TABLE`).
/// * `span` - Source span.
#[must_use]
fn make_synthesized_group_entry(
    level: u8,
    name: DataEntryName,
    occurs: Option<OccursClause>,
    span: SourceSpan,
) -> DataEntry {
    let occurs_count = u8::from(occurs.is_some());
    DataEntry {
        level: LevelNumber::Hierarchy(level),
        name,
        redefines: None,
        renames: None,
        picture: None,
        usage: None,
        sign: None,
        occurs,
        sync: SyncAlignment::Unsynchronized,
        justified: JustificationMode::StandardLeft,
        blank_when_zero: BlankWhenZeroMode::Normal,
        value: None,
        flags: StorageLinkageFlags::default(),
        clause_counts: DataClauseCounts {
            occurs_count,
            ..DataClauseCounts::default()
        },
        span,
    }
}

/// Returns `true` when `w` begins a named `CD ... FOR INPUT` clause rather than a positional field name.
///
/// # Arguments
///
/// * `w` - Optional uppercase keyword token at cursor.
#[must_use]
fn is_input_cd_clause_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "SYMBOLIC"
                | "QUEUE"
                | "SUB-QUEUE-1"
                | "SUB-QUEUE-2"
                | "SUB-QUEUE-3"
                | "MESSAGE"
                | "DATE"
                | "TIME"
                | "SOURCE"
                | "TEXT"
                | "END"
                | "STATUS"
                | "COUNT"
        )
    )
}

/// Returns `true` when `w` begins a named `CD ... FOR OUTPUT` clause (terminating `INDEXED BY` identifiers).
///
/// # Arguments
///
/// * `w` - Optional uppercase keyword token at cursor.
#[must_use]
fn is_output_cd_clause_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some("DESTINATION" | "TEXT" | "STATUS" | "ERROR" | "SYMBOLIC")
    )
}

/// Returns `true` when `w` begins a named `CD ... FOR I-O` clause rather than a positional field name.
///
/// # Arguments
///
/// * `w` - Optional uppercase keyword token at cursor.
#[must_use]
fn is_io_cd_clause_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some("SYMBOLIC" | "MESSAGE" | "DATE" | "TIME" | "TERMINAL" | "TEXT" | "END" | "STATUS")
    )
}
