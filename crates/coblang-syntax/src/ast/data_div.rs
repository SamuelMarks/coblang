//! Typed AST nodes for the COBOL `DATA DIVISION` (`FILE`, `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`, `REPORT`, and `SCREEN` sections).

use coblang_common::{LevelNumber, SourceSpan, SymbolId};

/// Distinguishes `FD` (File Description) from `SD` (Sort-Merge File Description).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FdOrSd {
    /// Standard file description (`FD`).
    Fd,
    /// Sort-merge file description (`SD`).
    Sd,
}

/// Nested visibility of a file connector, data item, or report (`IS GLOBAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlobalVisibility {
    /// Visible only in the declaring unit.
    Local,
    /// Visible to contained nested programs (`IS GLOBAL`).
    Global,
}

/// Cross-module shared storage linkage (`IS EXTERNAL [AS "name"]`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExternalLinkage {
    /// Private to the compilation unit.
    Internal,
    /// Shared external segment (`IS EXTERNAL`), with optional external alias literal.
    External(Option<SymbolId>),
}

/// `RECORD CONTAINS` / `RECORD IS VARYING` size specification on an `FD` or `SD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordSizeClause {
    /// Fixed or static range `RECORD CONTAINS min [TO max] CHARACTERS`.
    Contains {
        /// Minimum (or exact) byte length.
        min_bytes: u32,
        /// Optional maximum byte length.
        max_bytes: Option<u32>,
    },
    /// Variable-length `RECORD IS VARYING [IN SIZE] [[FROM min] [TO max]] [DEPENDING ON data-name]`.
    Varying {
        /// Optional minimum byte length.
        min_bytes: Option<u32>,
        /// Optional maximum byte length.
        max_bytes: Option<u32>,
        /// Optional `DEPENDING ON` qualified identifier.
        depending_on: Option<Vec<SymbolId>>,
    },
}

/// `LINAGE IS ...` logical page layout specification on a sequential `FD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinageSpec {
    /// Body line count literal or data-name path.
    pub body_lines: Vec<SymbolId>,
    /// Optional `WITH FOOTING AT` line number or data-name path.
    pub footing_at: Option<Vec<SymbolId>>,
    /// Optional `LINES AT TOP` count or data-name path.
    pub lines_at_top: Option<Vec<SymbolId>>,
    /// Optional `LINES AT BOTTOM` count or data-name path.
    pub lines_at_bottom: Option<Vec<SymbolId>>,
    /// Source span.
    pub span: SourceSpan,
}

/// Extended `FD`/`SD` clause spans and vendor syntax metadata preserved for semantic diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FdSyntaxMeta {
    /// Optional `RECORDING MODE IS <sym>` specification and clause span.
    pub recording_mode: Option<(SymbolId, SourceSpan)>,
    /// Span of the `CODE-SET` clause when present.
    pub code_set_span: Option<SourceSpan>,
    /// Optional `FOR item1, item2, ...` targets on `CODE-SET` `(qualified_path, item_span)`.
    pub code_set_for_items: Vec<(Vec<SymbolId>, SourceSpan)>,
    /// Span of the `DEPENDING [ON] <target>` item in `RECORD ... DEPENDING ON`.
    pub depending_on_span: Option<SourceSpan>,
    /// Span of `RECORD CONTAINS ... DEPENDING ON` when `CONTAINS` + `DEPENDING` were combined.
    pub contains_depending_span: Option<SourceSpan>,
    /// `VALUE OF FILE-ID ...` clauses `(optional_unquoted_var_sym, clause_span)`.
    pub value_of_clauses: Vec<(Option<SymbolId>, SourceSpan)>,
}

/// `FD` or `SD` file description entry together with its associated `01` record descriptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FdSdEntry {
    /// `FD` vs `SD` classification.
    pub kind: FdOrSd,
    /// File connector symbol matching a `SELECT` entry.
    pub file_name: SymbolId,
    /// `IS EXTERNAL` attribute.
    pub external: ExternalLinkage,
    /// `IS GLOBAL` attribute.
    pub global: GlobalVisibility,
    /// Optional `RECORD CONTAINS` / `RECORD IS VARYING` specification.
    pub record_size: Option<RecordSizeClause>,
    /// Optional `LINAGE` page specification.
    pub linage: Option<LinageSpec>,
    /// Associated `REPORT IS / REPORTS ARE` report names.
    pub reports: Vec<SymbolId>,
    /// Associated `REPORT IS / REPORTS ARE` `(report_name, span)` pairs.
    pub report_spans: Vec<(SymbolId, SourceSpan)>,
    /// Optional span of `LABEL RECORDS` clause for dialect diagnostics.
    pub label_records_span: Option<SourceSpan>,
    /// Optional span of `DATA RECORD(S)` clause for dialect diagnostics.
    pub data_records_span: Option<SourceSpan>,
    /// Optional span of `RECORD CONTAINS` clause for `LINE SEQUENTIAL` diagnostics.
    pub record_clause_span: Option<SourceSpan>,
    /// Span immediately following the `FD`/`SD` header period (for missing-record diagnostics).
    pub after_fd_span: SourceSpan,
    /// Associated `CODE-SET IS` alphabet name.
    pub code_set: Option<SymbolId>,
    /// Extended `FD`/`SD` clause metadata for diagnostics.
    pub syntax_meta: FdSyntaxMeta,
    /// Child record description entries (`01`..`88`).
    pub records: Vec<DataEntry>,
    /// Source span of the `FD`/`SD` header.
    pub span: SourceSpan,
}

/// Explicit identifier vs implicit/explicit `FILLER` on a Data Division entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataEntryName {
    /// Named data item, condition-name, or constant.
    Named(SymbolId),
    /// Unnamed or explicit `FILLER` item.
    Filler,
}

/// Exhaustive COBOL `USAGE` storage representation (all 28 ISO/IBM/MF/`GnuCOBOL` usages).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UsageKind {
    /// `USAGE DISPLAY` (character / zoned decimal).
    Display,
    /// `USAGE DISPLAY-1` (DBCS).
    Display1,
    /// `USAGE NATIONAL` (`UTF-16`).
    National,
    /// `USAGE UTF-8`.
    Utf8,
    /// `USAGE BINARY` / `COMP` / `COMP-4`.
    Binary,
    /// `USAGE COMP-5` (native binary full bit range).
    Comp5,
    /// `USAGE PACKED-DECIMAL` / `COMP-3` (BCD with sign nibble).
    PackedDecimal,
    /// `USAGE COMP-6` (unsigned packed BCD).
    Comp6,
    /// `USAGE COMP-X` (big-endian unsigned raw binary bytes).
    CompX,
    /// `USAGE COMP-N` (native unsigned raw binary bytes).
    CompN,
    /// `USAGE COMP-1` / `FLOAT-SHORT` (IEEE `f32`).
    FloatShort,
    /// `USAGE COMP-2` / `FLOAT-LONG` (IEEE `f64`).
    FloatLong,
    /// `USAGE FLOAT-EXTENDED` (IEEE `f128`).
    FloatExtended,
    /// `USAGE FLOAT-DECIMAL-16` (IEEE 754 `decimal64`).
    FloatDecimal16,
    /// `USAGE FLOAT-DECIMAL-34` (IEEE 754 `decimal128`).
    FloatDecimal34,
    /// `USAGE BINARY-CHAR SIGNED` (`i8`).
    BinaryCharSigned,
    /// `USAGE BINARY-CHAR UNSIGNED` (`u8`).
    BinaryCharUnsigned,
    /// `USAGE BINARY-SHORT SIGNED` (`i16`).
    BinaryShortSigned,
    /// `USAGE BINARY-SHORT UNSIGNED` (`u16`).
    BinaryShortUnsigned,
    /// `USAGE BINARY-LONG SIGNED` (`i32`).
    BinaryLongSigned,
    /// `USAGE BINARY-LONG UNSIGNED` (`u32`).
    BinaryLongUnsigned,
    /// `USAGE BINARY-DOUBLE SIGNED` (`i64`).
    BinaryDoubleSigned,
    /// `USAGE BINARY-DOUBLE UNSIGNED` (`u64`).
    BinaryDoubleUnsigned,
    /// `USAGE BINARY-C-LONG SIGNED` (platform C `long`).
    BinaryCLongSigned,
    /// `USAGE BINARY-C-LONG UNSIGNED` (platform C `unsigned long`).
    BinaryCLongUnsigned,
    /// `USAGE BIT` (`PIC 1` boolean/bit string).
    Bit,
    /// `USAGE INDEX`.
    Index,
    /// `USAGE POINTER` (data pointer).
    Pointer,
    /// `USAGE PROGRAM-POINTER`.
    ProgramPointer,
    /// `USAGE FUNCTION-POINTER`.
    FunctionPointer,
    /// `USAGE ASYNC-HANDLE` (`ISO/IEC 1989:2023`).
    AsyncHandle,
    /// `USAGE OBJECT REFERENCE [class-name]`.
    ObjectReference(Option<SymbolId>),
}

/// Sign position (`LEADING` vs `TRAILING`) in `SIGN IS ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignPlacement {
    /// Sign on most-significant digit (`LEADING`).
    Leading,
    /// Sign on least-significant digit (`TRAILING`).
    Trailing,
}

/// Sign byte separation (`SEPARATE CHARACTER` vs embedded overpunch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignSeparation {
    /// Overpunched into digit byte.
    Embedded,
    /// Dedicated `+` / `-` byte (`SEPARATE CHARACTER`).
    SeparateCharacter,
}

/// `SIGN IS {LEADING | TRAILING} [SEPARATE CHARACTER]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SignClause {
    /// Leading vs trailing position.
    pub placement: SignPlacement,
    /// Embedded vs separate character.
    pub separation: SignSeparation,
}

/// Sort direction for `ASCENDING` / `DESCENDING KEY IS` on `OCCURS` or `SORT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyOrder {
    /// Ascending key order.
    Ascending,
    /// Descending key order.
    Descending,
}

/// Key specification inside an `OCCURS` table declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccursKeySpec {
    /// Ascending or descending order.
    pub order: KeyOrder,
    /// Key field paths.
    pub keys: Vec<Vec<SymbolId>>,
}

/// Upper bound of an `OCCURS` dimension (`fixed/max` vs `UNBOUNDED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OccursUpperBound {
    /// Finite maximum element count.
    Bounded(u32),
    /// ISO/IBM `OCCURS ... TO UNBOUNDED DEPENDING ON ...`.
    Unbounded,
}

/// `VARYING index-name [FROM init] [BY step]` specification on an `OCCURS` clause (`ISO/IEC 1989:2002`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccursVaryingSpec {
    /// Index data-item symbol stepped across each occurrence.
    pub index_sym: SymbolId,
    /// Optional `FROM` initial value atom (defaults to `1`).
    pub from: Option<ValueAtom>,
    /// Optional `BY` increment value atom (defaults to `1`).
    pub by: Option<ValueAtom>,
}

/// ISO/IEC 1989:2014 `OCCURS DYNAMIC [CAPACITY [IN] cap-name] [FROM min] [TO max] [INITIALIZED]` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicOccursSpec {
    /// Optional implicit/explicit capacity integer item name (`CAPACITY [IN] cap-name`).
    pub capacity_sym: Option<SymbolId>,
    /// Optional minimum initial/floor capacity (`FROM int`).
    pub from: Option<u32>,
    /// Optional maximum ceiling capacity (`TO int`).
    pub to: Option<u32>,
    /// Whether newly grown occurrences are initialized to their `VALUE` / default (`INITIALIZED`).
    pub initialized: bool,
    /// Source span of the `DYNAMIC` keyword.
    pub span: SourceSpan,
}

/// Additional clause-level spans and syntax flags captured while parsing an `OCCURS` clause.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OccursSyntaxMeta {
    /// `true` when an explicit `TO` upper bound (`OCCURS min TO max`) was written.
    pub has_to_clause: bool,
    /// Span of the `DEPENDING [ON] <target>` target token, if present.
    pub depending_on_span: Option<SourceSpan>,
    /// Per-`OccursKeySpec` key-path start spans (parallel to `OccursClause::keys`).
    pub key_spans: Vec<Vec<SourceSpan>>,
    /// First `ASCENDING`/`DESCENDING` span appearing after `INDEXED BY`, if any.
    pub indexed_before_key_span: Option<SourceSpan>,
    /// Declared `VARYING idx [FROM init] [BY step]` clauses on this dimension.
    pub varying_specs: Vec<OccursVaryingSpec>,
    /// Optional ISO-2014 `OCCURS DYNAMIC ...` capacity/bounds/initialization metadata.
    pub dynamic_spec: Option<DynamicOccursSpec>,
}

/// `OCCURS [min TO] {max | UNBOUNDED} [TIMES] [DEPENDING ON odo] [KEY ...] [INDEXED BY ...]` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccursClause {
    /// Minimum occurrences (equals `max` for fixed-length tables).
    pub min: u32,
    /// Maximum occurrences or `Unbounded`.
    pub max: OccursUpperBound,
    /// Optional `DEPENDING ON` qualified object path.
    pub depending_on: Option<Vec<SymbolId>>,
    /// Declared `ASCENDING`/`DESCENDING KEY` clauses for `SEARCH ALL` / table `SORT`.
    pub keys: Vec<OccursKeySpec>,
    /// Implicitly defined `INDEXED BY` index-names.
    pub indexed_by: Vec<SymbolId>,
    /// Extra syntax-validation spans and flags.
    pub meta: OccursSyntaxMeta,
    /// Source span of the `OCCURS` clause.
    pub span: SourceSpan,
}

/// `SYNCHRONIZED [LEFT | RIGHT]` alignment specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncAlignment {
    /// Unaligned byte packing (default).
    Unsynchronized,
    /// `SYNCHRONIZED` (unspecified side).
    SyncDefault,
    /// `SYNCHRONIZED LEFT`.
    SyncLeft,
    /// `SYNCHRONIZED RIGHT`.
    SyncRight,
}

/// `JUSTIFIED RIGHT` alignment mode on alphanumeric/alphabetic/national items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JustificationMode {
    /// Standard left-justified character storage.
    StandardLeft,
    /// `JUSTIFIED [RIGHT]` right-aligned character storage.
    JustifiedRight,
}

/// `BLANK WHEN ZERO` editing specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlankWhenZeroMode {
    /// Normal zero formatting.
    Normal,
    /// Fill entire field with spaces when value is zero (`BLANK WHEN ZERO`).
    BlankWhenZero,
}

/// Literal or figurative atom inside a `VALUE` clause or `88` condition range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueAtom {
    /// String/hex/national/bit literal bytes + raw display text symbol.
    String {
        /// Raw decoded bytes.
        bytes: Vec<u8>,
        /// Prefix kind (`Plain`, `HexX`, `NationalN`, etc.).
        prefix: crate::token::StringPrefix,
    },
    /// Signed or unsigned integer literal symbol.
    Integer(SymbolId),
    /// Signed or unsigned decimal literal (`digits`, `scale`, `sign`).
    Decimal {
        /// Unscaled digit string symbol.
        digits: SymbolId,
        /// Fractional digit count.
        scale: coblang_common::ScaleFactor,
        /// Explicit sign.
        sign: crate::token::LiteralSign,
    },
    /// Scientific floating-point literal symbol.
    Float(SymbolId),
    /// Figurative constant (`ZERO`, `SPACE`, `HIGH-VALUE`, `LOW-VALUE`, `QUOTE`, `NULL`, `ALL lit`).
    Figurative(FigurativeValue),
    /// Symbolic character or `78` level constant identifier.
    Identifier(SymbolId),
}

/// Figurative constant classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FigurativeValue {
    /// `ZERO` / `ZEROS` / `ZEROES`.
    Zero,
    /// `SPACE` / `SPACES`.
    Space,
    /// `HIGH-VALUE` / `HIGH-VALUES`.
    HighValue,
    /// `LOW-VALUE` / `LOW-VALUES`.
    LowValue,
    /// `QUOTE` / `QUOTES`.
    Quote,
    /// `NULL` / `NULLS`.
    Null,
    /// `ALL <literal>` repeating pattern.
    All(Vec<u8>),
}

/// Single value or inclusive `low THRU high` range inside `VALUE IS ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueRange {
    /// Single value or lower bound.
    pub low: ValueAtom,
    /// Optional `THRU` / `THROUGH` upper bound (for `88` condition names).
    pub high: Option<ValueAtom>,
    /// Span of this value or range.
    pub span: SourceSpan,
}

/// `VALUE IS ...` and `WHEN SET TO FALSE IS ...` clause on a Data Division entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueClause {
    /// Primary value(s) or `88` condition ranges.
    pub values: Vec<ValueRange>,
    /// Optional ISO 2002+ `WHEN SET TO FALSE IS atom` on level-`88` items.
    pub false_value: Option<ValueAtom>,
    /// Source span of the `VALUE` clause.
    pub span: SourceSpan,
}

/// `66 name RENAMES start-item [THRU end-item]` range specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamesRange {
    /// Qualified path of first renamed item.
    pub from: Vec<SymbolId>,
    /// Optional qualified path of inclusive ending item (`THRU` / `THROUGH`).
    pub thru: Option<Vec<SymbolId>>,
    /// Source span.
    pub span: SourceSpan,
}

/// Role of a level-`88` entry during ISO Data Division `VALIDATE` content checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Validate88Role {
    /// `88 ... VALID VALUE ...` — item value must match at least one `VALID` condition.
    Valid,
    /// `88 ... INVALID VALUE ...` — item value must not match this `INVALID` condition.
    Invalid,
}

/// `DEFAULT IS {NONE | literal}` specification on a Data Division entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidateDefaultSpec {
    /// `DEFAULT IS NONE`.
    NoneSpec,
    /// `DEFAULT IS <atom>`.
    Atom(ValueAtom),
}

/// Validation stage selector in `VALIDATE-STATUS ... WHEN ERROR ON <stage>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValidateStageFilter {
    /// Matches any validation failure (`ALL` or omitted stage).
    All,
    /// Matches format failures (`ON FORMAT`).
    Format,
    /// Matches content/`88` failures (`ON CONTENT`).
    Content,
    /// Matches relation/`INVALID WHEN` failures (`ON RELATION`).
    Relation,
}

/// `VALIDATE-STATUS` rule declared on a Data Division entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateStatusClause {
    /// Qualified path of the status destination data item.
    pub target: Vec<SymbolId>,
    /// Optional explicit error literal atom (`None` writes stage code `1`/`2`/`3` on error and `0` on valid).
    pub error_value: Option<ValueAtom>,
    /// Validation stage filter.
    pub stage: ValidateStageFilter,
}

/// ISO/IEC 1989:2002+ Data Division `VALIDATE` clauses (`DESTINATION`, `DEFAULT`, `PRESENT WHEN`, `INVALID`, `VALIDATE-STATUS`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataValidationSpec {
    /// `DESTINATION IS dest-1 ...` target paths updated when the item validates cleanly.
    pub destinations: Vec<Vec<SymbolId>>,
    /// Full [`super::proc_div::DataRef`] targets for `DESTINATION` entries carrying explicit subscripts or refmods.
    pub destination_refs: Vec<Option<super::proc_div::DataRef>>,
    /// Optional `DEFAULT IS {NONE | atom}` clause.
    pub default_value: Option<ValidateDefaultSpec>,
    /// Optional `PRESENT WHEN <condition>` presence guard.
    pub present_when: Option<Box<super::proc_div::Condition>>,
    /// Optional `INVALID [WHEN] <condition>` relation predicate.
    pub invalid_when: Option<Box<super::proc_div::Condition>>,
    /// Optional level-`88` `VALID` / `INVALID` role.
    pub cond88_role: Option<Validate88Role>,
    /// `VALIDATE-STATUS` clauses attached to this entry.
    pub status_clauses: Vec<ValidateStatusClause>,
}

/// Unit qualifier on a pre-`PICTURE` `COBOL-60`/`61` `SIZE [IS] integer [CHARACTERS | DIGITS]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cobol60SizeUnit {
    /// Unqualified `SIZE [IS] integer`.
    Unspecified,
    /// `SIZE [IS] integer CHARACTER[S]`.
    Characters,
    /// `SIZE [IS] integer DIGIT[S]`.
    Digits,
}

/// Pre-`PICTURE` `COBOL-60`/`61` `SIZE [IS] integer [CHARACTERS | DIGITS]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cobol60SizeClause {
    /// Declared character or digit count.
    pub count: u32,
    /// Optional `CHARACTERS` vs `DIGITS` qualifier.
    pub unit: Cobol60SizeUnit,
    /// Source span of the `SIZE` clause.
    pub span: SourceSpan,
}

/// Pre-`PICTURE` `COBOL-60`/`61` `CLASS [IS] {ALPHANUMERIC | NUMERIC | ALPHABETIC | AN | N | A}` category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cobol60ClassKind {
    /// `ALPHANUMERIC` or `AN`.
    Alphanumeric,
    /// `NUMERIC` or `N`.
    Numeric,
    /// `ALPHABETIC` or `A`.
    Alphabetic,
}

/// Direction in a `COBOL-60`/`61` `POINT [LOCATION] [IS] {LEFT | RIGHT} integer [PLACES | BITS]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cobol60PointDirection {
    /// `LEFT n` — assumed radix point is `n` positions left of least-significant digit (`scale = +n`).
    Left,
    /// `RIGHT n` — assumed radix point is `n` positions right of least-significant digit (`scale = -n`).
    Right,
}

/// Position unit in a `COBOL-60`/`61` `POINT [LOCATION] [IS] {LEFT | RIGHT} integer [PLACES | BITS]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cobol60PointUnit {
    /// Decimal digit places (`PLACE[S]` or omitted).
    Places,
    /// Binary bit positions (`BIT[S]`).
    Bits,
}

/// Pre-`PICTURE` `COBOL-60`/`61` `POINT [LOCATION] [IS] {LEFT | RIGHT} integer [PLACES | BITS]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cobol60PointClause {
    /// `LEFT` vs `RIGHT` direction from least-significant end.
    pub direction: Cobol60PointDirection,
    /// Count of places or bits.
    pub count: u32,
    /// `PLACES` vs `BITS` unit.
    pub unit: Cobol60PointUnit,
    /// Source span of the `POINT` clause.
    pub span: SourceSpan,
}

/// Whether a `COBOL-60`/`61` `SIGNED` clause was specified on an elementary entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Cobol60SignPresence {
    /// No `SIGNED` clause present.
    #[default]
    Unspecified,
    /// `SIGNED` clause present.
    Signed,
}

/// Pre-`PICTURE` `COBOL-60` report/display editing clause (`ZERO SUPPRESS`, `CHECK PROTECT`, `FLOAT DOLLAR SIGN`, `DOLLAR SIGN`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cobol60EditKind {
    /// `ZERO SUPPRESS` (leading zero suppression to spaces).
    ZeroSuppress,
    /// `CHECK PROTECT` (leading zero suppression to `'*'`).
    CheckProtect,
    /// `FLOAT DOLLAR [SIGN]` (floating currency symbol).
    FloatDollarSign,
    /// `DOLLAR [SIGN]` (fixed leading currency symbol).
    DollarSign,
}

/// Bundled pre-`PICTURE` `COBOL-60` / `COBOL-61` elementary `DATA DIVISION` clauses.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cobol60ElementarySpec {
    /// Optional `SIZE [IS] integer [CHARACTERS | DIGITS]` clause.
    pub size: Option<Cobol60SizeClause>,
    /// Optional `CLASS [IS] ...` clause and its span.
    pub class: Option<(Cobol60ClassKind, SourceSpan)>,
    /// Optional `POINT [LOCATION] [IS] {LEFT | RIGHT} integer [PLACES | BITS]` clause.
    pub point: Option<Cobol60PointClause>,
    /// Whether `SIGNED` was specified.
    pub sign: Cobol60SignPresence,
    /// Span of `SIGNED` when present.
    pub sign_span: Option<SourceSpan>,
    /// Optional editing clause (`ZERO SUPPRESS`, `CHECK PROTECT`, `FLOAT DOLLAR SIGN`, `DOLLAR SIGN`).
    pub edit: Option<(Cobol60EditKind, SourceSpan)>,
}

/// Synthesized accessor mode on an OO data-item `PROPERTY [WITH NO {GET | SET}]` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataPropertyAccess {
    /// Synthesize both getter and setter methods (`PROPERTY`).
    GetAndSet,
    /// Synthesize getter only (`PROPERTY WITH NO SET`).
    GetOnly,
    /// Synthesize setter only (`PROPERTY WITH NO GET`).
    SetOnly,
}

/// Target OO compartment constraint on `USAGE OBJECT REFERENCE [FACTORY OF] ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ObjectRefTargetCompartment {
    /// Instance (`OBJECT`) reference (default).
    #[default]
    Object,
    /// `FACTORY [OF] class-name` reference.
    FactoryOf,
}

/// Subtype polymorphism constraint on `USAGE OBJECT REFERENCE [ONLY] class-name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ObjectRefPolymorphism {
    /// Accepts subclasses and implementing classes (default).
    #[default]
    Polymorphic,
    /// `ONLY class-name` — requires exact class identity (disallows subclasses and interfaces).
    ExactOnly,
}

/// Bundled ISO-2002 `USAGE OBJECT REFERENCE` modifiers (`FACTORY OF` and `ONLY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ObjectRefModifiers {
    /// Target compartment (`Object` vs `FactoryOf`).
    pub compartment: ObjectRefTargetCompartment,
    /// Subtype polymorphism (`Polymorphic` vs `ExactOnly`).
    pub polymorphism: ObjectRefPolymorphism,
    /// Whether `ONLY` was explicitly written (even when no class name followed).
    pub explicit_only_span: Option<SourceSpan>,
}

/// Nominal vs structural typing strength on `IS TYPEDEF [STRONG]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TypedefStrength {
    /// Weak / structural `IS TYPEDEF` (default).
    #[default]
    Weak,
    /// Nominal `IS TYPEDEF [IS] STRONG` (`ISO/IEC 1989:2002`).
    Strong,
}

/// Dynamic/special storage flags (`BASED`, `ANY LENGTH`, `DYNAMIC LENGTH`, `IS TYPEDEF`, `CONSTANT`, `VALIDATE`, `COBOL-60` clauses).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageLinkageFlags {
    /// `IS EXTERNAL` attribute.
    pub external: ExternalLinkage,
    /// `IS GLOBAL` attribute.
    pub global: GlobalVisibility,
    /// Allocation residency (`Static`, `ConstantSection`, `Based`, `Constant`).
    pub residency: ResidencyKind,
    /// Length variability (`Fixed`, `AnyLength`, `DynamicLength`).
    pub length_mode: LengthVariability,
    /// Type definition / instantiation (`Instance`, `Typedef`, `TypeRef(sym)`, `SameAs(path)`).
    pub type_role: TypeRole,
    /// Optional `IS SPECIAL-NAMES {CRT STATUS | CURSOR}` binding.
    pub special_names_role: Option<super::report_screen::SpecialNamesDataRole>,
    /// Optional ISO Data Division `VALIDATE` clauses.
    pub validation: Option<Box<DataValidationSpec>>,
    /// Optional ISO 2023 `DEPENDING [ON] <qualified-name>` attached to an elementary `PICTURE L` item.
    pub pic_depending_on: Option<(Vec<SymbolId>, SourceSpan)>,
    /// Optional pre-`PICTURE` `COBOL-60` / `COBOL-61` elementary clauses (`SIZE`, `CLASS`, `POINT`, `SIGNED`, editing).
    pub cobol60: Option<Box<Cobol60ElementarySpec>>,
    /// Optional OO `PROPERTY [WITH NO {GET | SET}]` clause.
    pub property: Option<DataPropertyAccess>,
    /// ISO-2002 `USAGE OBJECT REFERENCE` modifiers (`FACTORY OF`, `ONLY`).
    pub obj_ref_modifiers: ObjectRefModifiers,
    /// Optional ISO-2014 `USAGE FUNCTION-POINTER [TO] [FUNCTION] prototype-name` target prototype symbol.
    pub fn_ptr_prototype: Option<SymbolId>,
    /// Optional ISO-2023 `BYTE-LENGTH [IS] m` byte-capacity override on `USAGE UTF-8` items.
    pub utf8_byte_length: Option<(u32, SourceSpan)>,
}

impl Default for StorageLinkageFlags {
    /// Returns standard concrete fixed-length private storage flags.
    fn default() -> Self {
        Self {
            external: ExternalLinkage::Internal,
            global: GlobalVisibility::Local,
            residency: ResidencyKind::AutomaticOrStatic,
            length_mode: LengthVariability::Fixed,
            type_role: TypeRole::DataInstance,
            special_names_role: None,
            validation: None,
            pic_depending_on: None,
            cobol60: None,
            property: None,
            obj_ref_modifiers: ObjectRefModifiers::default(),
            fn_ptr_prototype: None,
            utf8_byte_length: None,
        }
    }
}

/// Memory allocation residency of a Data Division item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResidencyKind {
    /// Standard section-allocated storage (`WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`, `FILE`).
    AutomaticOrStatic,
    /// Read-only static storage declared in `CONSTANT SECTION` (`COBOL-60`..=`COBOL-65`).
    ConstantSection,
    /// Heap/pointer-backed `BASED` item (`ALLOCATE` / `SET ADDRESS OF`).
    Based,
    /// Compile-time `01 name CONSTANT [IS GLOBAL] AS literal` or level `78`.
    CompileTimeConstant,
}

/// Elementary item length variability (`ANY LENGTH` / `ANY NUMERIC` / `DYNAMIC LENGTH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LengthVariability {
    /// Compile-time fixed byte/character count.
    Fixed,
    /// `ANY LENGTH` `LINKAGE` / `RETURNING` item.
    AnyLength,
    /// `ANY NUMERIC` `LINKAGE` / `RETURNING` item.
    AnyNumeric,
    /// ISO 2014+ `DYNAMIC LENGTH` item.
    DynamicLength,
}

/// Syntactic keyword form used to instantiate a `TYPEDEF` (`TYPE [TO]` vs `[USAGE]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeInstanceSyntax {
    /// ISO 2002+ `TYPE [TO] type-name`.
    TypeKeyword,
    /// Micro Focus / `GnuCOBOL` `[USAGE [IS]] type-name`.
    UsageKeyword,
}

/// ISO 2002+ `TYPEDEF` / `USAGE TYPE` / `SAME AS` / `LIKE` role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeRole {
    /// Regular data item instance.
    DataInstance,
    /// `IS TYPEDEF [STRONG]` type template, optionally derived from `(base_sym, syntax)`.
    Typedef {
        /// Optional base `(type_sym, syntax)` when deriving from an existing `TYPEDEF`.
        base: Option<(SymbolId, TypeInstanceSyntax)>,
        /// Weak vs `STRONG` nominal typing strength.
        strength: TypedefStrength,
    },
    /// `TYPE [TO] type-name` or `[USAGE] type-name` instantiation.
    TypeInstance {
        /// Referenced `TYPEDEF` symbol.
        type_sym: SymbolId,
        /// Syntactic form (`TypeKeyword` vs `UsageKeyword`) for dialect conformance checks.
        syntax: TypeInstanceSyntax,
    },
    /// `SAME AS data-name` layout clone.
    SameAs(Vec<SymbolId>),
    /// `LIKE data-name [( [+|-]n )]` elementary picture/length clone.
    Like {
        /// Qualified target data-name path.
        path: Vec<SymbolId>,
        /// Optional signed length/digit adjustment (`(+1)`, `(1)`, `(-2)`).
        length_delta: i32,
    },
}

/// Singular `VALUE` vs plural `VALUES` keyword form on a Data Division entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ValueKeywordForm {
    /// `VALUE [IS]` singular keyword form.
    #[default]
    SingularValue,
    /// `VALUES [ARE]` plural keyword form.
    PluralValues,
}

/// Provenance of a [`DataEntry`] with respect to `TYPEDEF` template expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypedefExpansionOrigin {
    /// Direct source-written Data Division entry.
    #[default]
    SourceEntry,
    /// Root entry of a top-level `TYPE` / `USAGE typedef-name` expansion.
    ExpandedRoot,
    /// Subordinate child entry cloned inside a `TYPEDEF` template expansion.
    ExpandedChild,
}

/// Clause multiplicity counters captured during arbitrary-order Data Division parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DataClauseCounts {
    /// Original source hierarchy level (`49`) when a group `TYPEDEF` instance was normalized downward (`0` otherwise).
    pub orig_hierarchy_level: u8,
    /// `TYPEDEF` expansion provenance used to bound subordinate-child lookahead.
    pub typedef_origin: TypedefExpansionOrigin,
    /// Number of `PIC`/`PICTURE` clauses on this entry.
    pub pic_count: u8,
    /// Number of `USAGE` clauses on this entry.
    pub usage_count: u8,
    /// Number of `OCCURS` clauses on this entry.
    pub occurs_count: u8,
    /// Number of `VALUE` clauses on this entry.
    pub value_count: u8,
    /// Singular `VALUE` vs plural `VALUES` keyword form.
    pub value_form: ValueKeywordForm,
    /// Number of `REDEFINES` clauses on this entry.
    pub redefines_count: u8,
    /// Whether `REDEFINES` appeared after another data description clause rather than immediately following entry-name.
    pub redefines_not_first: bool,
    /// Optional span of the `BLANK WHEN ZERO` clause for line-exact diagnostics.
    pub blank_zero_span: Option<SourceSpan>,
    /// Optional nominal `TYPEDEF IS STRONG` symbol attached to the root of an expanded `TYPE` instance.
    pub instantiated_strong_type: Option<SymbolId>,
}

/// Single Data Division entry (`01`..`49`, `66`, `77`, `78`, `88`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataEntry {
    /// Validated COBOL [`LevelNumber`].
    pub level: LevelNumber,
    /// Item name or `FILLER`.
    pub name: DataEntryName,
    /// Optional `REDEFINES target-name` (immediately following item name per ISO standard).
    pub redefines: Option<SymbolId>,
    /// Optional `66 ... RENAMES` range.
    pub renames: Option<RenamesRange>,
    /// Optional raw `PICTURE` string symbol + span.
    pub picture: Option<(SymbolId, SourceSpan)>,
    /// Optional explicit `USAGE` clause.
    pub usage: Option<UsageKind>,
    /// Optional `SIGN IS ...` clause.
    pub sign: Option<SignClause>,
    /// Optional `OCCURS` table specification.
    pub occurs: Option<OccursClause>,
    /// `SYNCHRONIZED` alignment mode.
    pub sync: SyncAlignment,
    /// `JUSTIFIED` mode.
    pub justified: JustificationMode,
    /// `BLANK WHEN ZERO` mode.
    pub blank_when_zero: BlankWhenZeroMode,
    /// Optional `VALUE` / `88` condition values / `78` constant value.
    pub value: Option<ValueClause>,
    /// Storage residency, visibility, and typedef flags.
    pub flags: StorageLinkageFlags,
    /// Clause repetition counts for duplicate-clause semantic checks.
    pub clause_counts: DataClauseCounts,
    /// Source span of the entire entry.
    pub span: SourceSpan,
}

pub use super::comm::CommDescriptionAst;
pub use super::report_screen::{RdEntry, ReportGroupEntry, ReportGroupType, ScreenEntry};

/// Complete `DATA DIVISION` AST node across all seven COBOL data sections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataDivision {
    /// `FILE SECTION` `FD` and `SD` entries.
    pub file_section: Vec<FdSdEntry>,
    /// `WORKING-STORAGE SECTION` entries.
    pub working_storage: Vec<DataEntry>,
    /// `LOCAL-STORAGE SECTION` entries.
    pub local_storage: Vec<DataEntry>,
    /// `LINKAGE SECTION` entries.
    pub linkage: Vec<DataEntry>,
    /// `COMMUNICATION SECTION` `CD` entries.
    pub communication_section: Vec<CommDescriptionAst>,
    /// `REPORT SECTION` `RD` entries.
    pub report_section: Vec<RdEntry>,
    /// `SCREEN SECTION` entries.
    pub screen_section: Vec<ScreenEntry>,
    /// Source span if explicitly present.
    pub span: Option<SourceSpan>,
}
