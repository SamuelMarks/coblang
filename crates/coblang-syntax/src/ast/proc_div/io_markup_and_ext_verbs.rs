//! Cohesive `io_markup_and_ext_verbs` submodule for `proc_div`.

use super::{DataRef, DeclarativeSection, Expr, ProcedureHeader, Stmt};
use coblang_common::{SourceSpan, SymbolId};

impl Stmt {
    /// Returns the enclosing [`SourceSpan`] of any [`Stmt`] variant.
    #[must_use]
    pub const fn span(&self) -> SourceSpan {
        match self {
            Self::Accept { span, .. }
            | Self::Add { span, .. }
            | Self::Allocate { span, .. }
            | Self::Alter { span, .. }
            | Self::Call { span, .. }
            | Self::Cancel { span, .. }
            | Self::Close { span, .. }
            | Self::Commit { span }
            | Self::Compute { span, .. }
            | Self::Continue { span, .. }
            | Self::Delete { span, .. }
            | Self::Display { span, .. }
            | Self::Divide { span, .. }
            | Self::Enter { span, .. }
            | Self::Entry { span, .. }
            | Self::EntryForGoTo { span, .. }
            | Self::Evaluate { span, .. }
            | Self::Exhibit { span, .. }
            | Self::Exit { span, .. }
            | Self::Free { span, .. }
            | Self::Generate { span, .. }
            | Self::GoTo { span, .. }
            | Self::GoToEntry { span, .. }
            | Self::Goback { span, .. }
            | Self::If { span, .. }
            | Self::Initialize { span, .. }
            | Self::Initiate { span, .. }
            | Self::Inspect { span, .. }
            | Self::Invoke { span, .. }
            | Self::JsonGenerate { span, .. }
            | Self::JsonParse { span, .. }
            | Self::Merge { span, .. }
            | Self::Move { span, .. }
            | Self::Multiply { span, .. }
            | Self::NextSentence { span }
            | Self::Open { span, .. }
            | Self::PerformInline { span, .. }
            | Self::PerformOutofLine { span, .. }
            | Self::Raise { span, .. }
            | Self::Read { span, .. }
            | Self::Release { span, .. }
            | Self::Resume { span, .. }
            | Self::Return { span, .. }
            | Self::Rewrite { span, .. }
            | Self::Rollback { span }
            | Self::Search { span, .. }
            | Self::Seek { span, .. }
            | Self::Set { span, .. }
            | Self::SortFile { span, .. }
            | Self::SortTable { span, .. }
            | Self::Start { span, .. }
            | Self::Stop { span, .. }
            | Self::StringVerb { span, .. }
            | Self::Subtract { span, .. }
            | Self::Suppress { span }
            | Self::Terminate { span, .. }
            | Self::Transform { span, .. }
            | Self::Unlock { span, .. }
            | Self::Unstring { span, .. }
            | Self::Validate { span, .. }
            | Self::Write { span, .. }
            | Self::XmlGenerate { span, .. }
            | Self::XmlParse { span, .. } => *span,
            Self::AcceptOmitted(spec) => spec.span,
            Self::Comm(spec) => spec.span(),
            Self::Cobol2023(spec) => spec.span(),
        }
    }
}

/// `[WITH] XML-DECLARATION` presence on `XML GENERATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmlDeclPresence {
    /// XML declaration prolog omitted.
    Omit,
    /// `[WITH] XML-DECLARATION` specified.
    Include,
}

/// `[WITH] ATTRIBUTES` presence on `XML GENERATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmlAttrPresence {
    /// Elementary children default to child elements.
    ElementsOnly,
    /// `[WITH] ATTRIBUTES` specified.
    WithAttributes,
}

/// `RETURNING NATIONAL` mode on `XML PARSE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmlNationalReturn {
    /// Default alphanumeric event delivery.
    Alphanumeric,
    /// `RETURNING NATIONAL` specified.
    National,
}

/// Target mode of `VALIDATING [WITH] [FILE] ...` on `XML PARSE` (`Phase G5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum XmlValidatingTargetKind {
    /// Default `VALIDATING [WITH] identifier/literal/mnemonic` (in-memory schema or `SPECIAL-NAMES. XML-SCHEMA`).
    #[default]
    BufferOrMnemonic,
    /// Explicit `VALIDATING [WITH] FILE expr` external schema path or `DDname`.
    ExplicitFile,
}

/// `[WITH] DETAIL` presence on `JSON PARSE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonDetailPresence {
    /// Standard anomaly handling.
    Standard,
    /// `[WITH] DETAIL` specified.
    WithDetail,
}

/// Node placement override in `XML GENERATE ... TYPE OF item IS ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmlNodeTypeClause {
    /// `ATTRIBUTE`.
    Attribute,
    /// `ELEMENT`.
    Element,
    /// `CONTENT`.
    Content,
}

/// Replacement target in `NAME [OF] item [IS] {literal | OMITTED}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupNameTarget {
    /// Renamed XML/JSON tag/property string (`SymbolId` in interner).
    Literal(SymbolId),
    /// `OMITTED` anonymous wrapper suppression.
    Omitted,
}

/// Single `NAME [OF] item [IS] {literal | OMITTED}` mapping entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkupNameClause {
    /// Referenced COBOL data item.
    pub target: DataRef,
    /// Replacement literal or `OMITTED`.
    pub override_name: MarkupNameTarget,
    /// Source span of the mapping entry.
    pub span: SourceSpan,
}

/// Single `TYPE [OF] item [IS] {ATTRIBUTE | ELEMENT | CONTENT}` entry on `XML GENERATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlTypeClause {
    /// Referenced COBOL data item.
    pub target: DataRef,
    /// Requested XML node placement.
    pub node_type: XmlNodeTypeClause,
    /// Source span of the mapping entry.
    pub span: SourceSpan,
}

/// Figurative predicate atom in `SUPPRESS ... WHEN ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupSuppressCond {
    /// `ZERO` / `ZEROS` / `ZEROES`.
    Zero,
    /// `SPACE` / `SPACES`.
    Space,
    /// `LOW-VALUE` / `LOW-VALUES`.
    LowValue,
    /// `HIGH-VALUE` / `HIGH-VALUES`.
    HighValue,
}

/// Category selector in `SUPPRESS EVERY [NUMERIC | NONNUMERIC] ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupSuppressGenericKind {
    /// Both numeric and non-numeric items.
    Any,
    /// `NUMERIC` items only.
    Numeric,
    /// `NONNUMERIC` items only.
    Nonnumeric,
}

/// XML node placement filter in `SUPPRESS EVERY ... [ELEMENT | ATTRIBUTE | CONTENT]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupSuppressNodeKind {
    /// Any XML/JSON node kind.
    Any,
    /// `ELEMENT` only.
    Element,
    /// `ATTRIBUTE` only.
    Attribute,
    /// `CONTENT` only.
    Content,
}

/// Subject of a `SUPPRESS` subclause (`item` vs generic `EVERY ...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkupSuppressSubject {
    /// Explicit field `SUPPRESS item [WHEN ...]`.
    Field(DataRef),
    /// Generic `SUPPRESS [EVERY [NUMERIC|NONNUMERIC] [ELEMENT|ATTRIBUTE|CONTENT]] WHEN ...`.
    Generic {
        /// Category filter.
        category: MarkupSuppressGenericKind,
        /// Node placement filter.
        node_kind: MarkupSuppressNodeKind,
    },
}

/// Single `SUPPRESS` subclause on `XML GENERATE`, `JSON GENERATE`, or `JSON PARSE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkupSuppressClause {
    /// Specific field or generic `EVERY` filter.
    pub subject: MarkupSuppressSubject,
    /// `OR`-combined figurative conditions (empty means unconditional suppression!).
    pub conditions: Vec<MarkupSuppressCond>,
    /// Source span of the subclause.
    pub span: SourceSpan,
}

/// Single `CONVERTING item TO/FROM [JSON] BOOLEAN [USING cond [AND false-lit]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonBoolClause {
    /// Referenced COBOL boolean/flag item.
    pub target: DataRef,
    /// Optional level-88 condition or truth literal symbol.
    pub cond_sym: Option<SymbolId>,
    /// Optional explicit false literal symbol following `AND`.
    pub false_sym: Option<SymbolId>,
    /// Source span of the entry.
    pub span: SourceSpan,
}

/// `DELETE record` vs `DELETE FILE file`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeleteKind {
    /// `DELETE file [RECORD]`.
    Record,
    /// `DELETE FILE file ...`.
    PhysicalFile,
}

/// `DIVIDE a INTO b` vs `DIVIDE a BY b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DivideOrientation {
    /// `DIVIDE divisor INTO dividend`.
    Into,
    /// `DIVIDE dividend BY divisor`.
    By,
}

/// `READ` traversal mode (`NextOrDefault`, `ExplicitNext`, `Previous`, or `Random`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadDirection {
    /// Omitted `NEXT`/`PREVIOUS`/`KEY` (`READ file`).
    NextOrDefault,
    /// Explicit `READ file NEXT`.
    ExplicitNext,
    /// Explicit `READ file PREVIOUS`.
    Previous,
    /// Explicit random read (`KEY IS`).
    Random,
}

/// Per-statement record lock modifier on `READ`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadLockSpec {
    /// Governed by the connector's `LOCK MODE`.
    Default,
    /// `READ ... WITH LOCK`.
    WithLock,
    /// `READ ... WITH KEPT LOCK`.
    WithKeptLock,
    /// `READ ... WITH NO LOCK`.
    WithNoLock,
    /// `READ ... IGNORING LOCK`.
    IgnoreLock,
    /// `READ ... NEXT/PREVIOUS ADVANCING ON LOCK` (skips locked records without blocking or locking).
    AdvancingOnLock,
}

/// Per-statement lock release modifier on `REWRITE` / `WRITE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RewriteLockSpec {
    /// Governed by the connector's `LOCK MODE`.
    #[default]
    Default,
    /// `REWRITE ... WITH NO LOCK` (releases any held lock on the rewritten record).
    WithNoLock,
    /// `REWRITE ... WITH [KEPT] LOCK` (retains record lock after rewrite).
    WithKeptLock,
}

/// ISO COBOL-2002/2023 & Micro Focus / `GnuCOBOL` `RETRY` lock-contention wait phrase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FileRetryPhrase {
    /// No `RETRY` phrase specified (fail immediately with `"51"` / `"61"`).
    #[default]
    None,
    /// `RETRY FOREVER` (poll until lock contention clears).
    Forever,
    /// `RETRY [FOR] <expr> SECOND[S]`.
    Seconds(Expr),
    /// `RETRY [FOR] <expr> TIMES`.
    Times(Expr),
}

/// Per-entry option on `OPEN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenOptionSpec {
    /// Standard `OPEN`.
    Standard,
    /// `OPEN ... WITH NO REWIND` (`"07"` on non-reel disk files).
    WithNoRewind,
    /// `OPEN INPUT ... REVERSED`.
    Reversed,
    /// `OPEN ... WITH LOCK` (exclusive file lock).
    WithLock,
    /// `OPEN ... SHARING WITH ALL OTHER`.
    SharingAllOther,
    /// `OPEN ... SHARING WITH NO OTHER` (exclusive file lock).
    SharingNoOther,
    /// `OPEN ... SHARING WITH READ ONLY`.
    SharingReadOnly,
}

/// Per-file disposition on `CLOSE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseDispositionSpec {
    /// Standard `CLOSE file`.
    Standard,
    /// `CLOSE file WITH LOCK` (permanent run-unit lock `"38"`).
    WithLock,
    /// `CLOSE file WITH NO REWIND` (`"07"` on non-reel disk files).
    WithNoRewind,
    /// `CLOSE file REEL/UNIT` (`"07"` on non-reel disk files).
    ReelUnit,
    /// `CLOSE file REEL/UNIT FOR REMOVAL` (`"07"` on non-reel disk files).
    ReelUnitForRemoval,
}

/// Positioning selector on `START`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartPositionSpec {
    /// Standard `START file [KEY IS rel_op key]`.
    KeyRelation,
    /// ISO 2023 `START file FIRST`.
    First,
    /// ISO 2023 `START file LAST`.
    Last,
}

/// Target subject kind of `WRITE` or `REWRITE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteTargetMode {
    /// Standard ISO `WRITE record-name` / `REWRITE record-name`.
    RecordName,
    /// GnuCOBOL/MF `WRITE FILE file-name FROM ...` / `REWRITE FILE file-name FROM ...`.
    FileName,
}

/// Distinguishes `AT END-OF-PAGE` from `INVALID KEY` handler clauses on `WRITE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteHandlerKind {
    /// No conditional handler clause specified.
    None,
    /// `[NOT] AT END-OF-PAGE` / `EOP`.
    EndOfPage,
    /// `[NOT] INVALID KEY`.
    InvalidKey,
}

/// `STOP RUN [RETURNING expr]` vs obsolete `STOP literal` / `STOP identifier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopKind {
    /// `STOP RUN [RETURNING / WITH NORMAL|ERROR STATUS expr]`.
    Run(Option<Expr>),
    /// Obsolete `STOP literal` / `STOP identifier` operator pause.
    Literal {
        /// Pause literal or identifier operand.
        expr: Expr,
        /// Span of the lookahead token immediately following `expr`.
        next_tok_span: SourceSpan,
    },
}

/// Period-terminated COBOL sentence (`stmt ... .`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence {
    /// Ordered statements inside the sentence.
    pub statements: Vec<Stmt>,
    /// Source span of the sentence.
    pub span: SourceSpan,
}

/// Named paragraph inside `PROCEDURE DIVISION` or a `ProcedureSection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paragraph {
    /// Paragraph identifier.
    pub name: SymbolId,
    /// Sentences inside the paragraph.
    pub sentences: Vec<Sentence>,
    /// Source span of the paragraph header.
    pub span: SourceSpan,
}

/// Named section (`name SECTION [segment-no].`) inside `PROCEDURE DIVISION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcedureSection {
    /// Section identifier.
    pub name: SymbolId,
    /// Optional COBOL-85 segment priority number (`00`..`99`).
    pub segment_priority: Option<u8>,
    /// Sentences preceding the first named paragraph in this section.
    pub initial_sentences: Vec<Sentence>,
    /// Named paragraphs within this section.
    pub paragraphs: Vec<Paragraph>,
    /// Source span of the section header.
    pub span: SourceSpan,
}

/// Complete `PROCEDURE DIVISION` AST node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcedureDivision {
    /// `USING` / `RETURNING` / `CHAINING` header.
    pub header: ProcedureHeader,
    /// `DECLARATIVES` sections.
    pub declaratives: Vec<DeclarativeSection>,
    /// Unsectioned top-level sentences preceding the first paragraph or section.
    pub initial_sentences: Vec<Sentence>,
    /// Unsectioned top-level paragraphs preceding the first section.
    pub paragraphs: Vec<Paragraph>,
    /// Named sections.
    pub sections: Vec<ProcedureSection>,
    /// Source span if explicitly present.
    pub span: Option<SourceSpan>,
}
