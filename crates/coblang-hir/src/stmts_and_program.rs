//! Cohesive `stmts_and_program` submodule for `src`.

use super::{
    DataCategory, HirCondition88, HirConstValue, HirDataItem, HirDeclRef, HirExpr,
    HirFileConnector, HirFileDeclSet, HirOpenMode, HirPlace, HirSortDirection, HirSortKeyDesc,
    HirStmt, HirType,
};
use crate::HirCommCd;
use crate::HirOoClassSpec;
use crate::HirReportPlan;
use crate::HirScreenPlan;
use crate::HirScreenSpecialRegs;
use coblang_common::{
    DataItemId, FileConnectorId, PointerByteWidth, ProcedureId, ProgramUnitId, ReportId, ScopeId,
    SourceSpan, SymbolId, TargetEndianness,
};

/// Duplicate-key tie-breaking order on [`HirSortFileStmt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirSortDuplicates {
    /// Unspecified order for equal keys.
    Arbitrary,
    /// `WITH DUPLICATES IN ORDER` (stable FIFO input order).
    InOrder,
}

/// File connector plus declarative bindings used in `SORT`/`MERGE` `USING` and `GIVING` phrases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSortTransferFile {
    /// Target [`FileConnectorId`].
    pub file: FileConnectorId,
    /// Candidate `DECLARATIVES` bindings.
    pub decls: HirFileDeclSet,
}

/// Input source of [`HirSortFileStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirSortInput {
    /// `USING file-1 ...` automatic open-read-release-close pump.
    Using(Vec<HirSortTransferFile>),
    /// `INPUT PROCEDURE IS start [THRU end]`.
    Procedure {
        /// Starting [`ProcedureId`].
        start: ProcedureId,
        /// Inclusive ending [`ProcedureId`].
        end: ProcedureId,
    },
}

/// Output sink of [`HirSortFileStmt`] and [`HirMergeFileStmt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirSortOutput {
    /// `GIVING file-1 ...` automatic open-return-write-close pump.
    Giving(Vec<HirSortTransferFile>),
    /// `OUTPUT PROCEDURE IS start [THRU end]`.
    Procedure {
        /// Starting [`ProcedureId`].
        start: ProcedureId,
        /// Inclusive ending [`ProcedureId`].
        end: ProcedureId,
    },
}

/// Payload of [`HirStmt::SortFile`] (`Milestone M16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSortFileStmt {
    /// `SD` sort-file connector.
    pub sd_file: FileConnectorId,
    /// Ordered multi-key specifications.
    pub keys: Vec<HirSortKeyDesc>,
    /// `WITH DUPLICATES IN ORDER` policy.
    pub duplicates: HirSortDuplicates,
    /// Optional `COLLATING SEQUENCE` index into `HirProgram::alphabets`.
    pub collating_alphabet: Option<usize>,
    /// `USING` files or `INPUT PROCEDURE`.
    pub input: HirSortInput,
    /// `GIVING` files or `OUTPUT PROCEDURE`.
    pub output: HirSortOutput,
    /// Synthesized `SORT-RETURN` special-register [`DataItemId`].
    pub sort_return_item: Option<DataItemId>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::MergeFile`] (`Milestone M16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirMergeFileStmt {
    /// `SD` merge-file connector.
    pub sd_file: FileConnectorId,
    /// Ordered multi-key specifications.
    pub keys: Vec<HirSortKeyDesc>,
    /// Optional `COLLATING SEQUENCE` index into `HirProgram::alphabets`.
    pub collating_alphabet: Option<usize>,
    /// Pre-sorted `USING` input file streams.
    pub using_files: Vec<HirSortTransferFile>,
    /// `GIVING` files or `OUTPUT PROCEDURE`.
    pub output: HirSortOutput,
    /// Synthesized `SORT-RETURN` special-register [`DataItemId`].
    pub sort_return_item: Option<DataItemId>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::ReleaseRecord`] (`Milestone M16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirReleaseStmt {
    /// Owning `SD` [`FileConnectorId`].
    pub sd_file: FileConnectorId,
    /// Released `01` `SD` record place.
    pub record_place: HirPlace,
    /// Pre-lowered `MOVE src TO sd_record` statements (`RELEASE ... FROM`).
    pub pre_from_moves: Vec<HirStmt>,
    /// Synthesized `SORT-RETURN` special-register [`DataItemId`].
    pub sort_return_item: Option<DataItemId>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Payload of [`HirStmt::ReturnRecord`] (`Milestone M16`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirReturnStmt {
    /// Owning `SD` [`FileConnectorId`].
    pub sd_file: FileConnectorId,
    /// Pre-lowered `MOVE sd_record TO dst` statements (`RETURN ... INTO`).
    pub into_moves: Vec<HirStmt>,
    /// `AT END` handler statements.
    pub at_end: Vec<HirStmt>,
    /// `NOT AT END` handler statements.
    pub not_at_end: Vec<HirStmt>,
    /// Synthesized `SORT-RETURN` special-register [`DataItemId`].
    pub sort_return_item: Option<DataItemId>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Target register of [`HirStmt::DisplayEnv`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirEnvTargetKind {
    /// `ENVIRONMENT-NAME` (`0`).
    EnvironmentName,
    /// `ENVIRONMENT-VALUE` (`1`).
    EnvironmentValue,
    /// `ARGUMENT-NUMBER` (`2`).
    ArgumentNumber,
    /// `COMMAND-LINE` (`3`).
    CommandLine,
}

/// Destination of [`HirSetPointerSpec`] (`USAGE POINTER`/`PROGRAM-POINTER` place or `ADDRESS OF` root slot).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirPointerTarget {
    /// Stored 8-byte `Pointer` or `ProgramPointer` place (`SET ptr TO ...`).
    PointerPlace(HirPlace),
    /// Dynamic base-pointer slot of a `01`/`77` `BASED` or `LINKAGE` root (`SET ADDRESS OF item TO ...`).
    BaseAddressOf(DataItemId),
}

/// Pointer byte-stepping direction in `SET ptr/ADDRESS OF item {UP | DOWN} BY expr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirStepDir {
    /// Add byte offset (`UP BY`).
    Up,
    /// Subtract byte offset (`DOWN BY`).
    Down,
}

/// Right-hand pointer source or adjustment in [`HirSetPointerSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirPointerValue {
    /// `NULL` / `NULLS` (`0`).
    Null,
    /// Runtime address of an addressable [`HirPlace`] (`ADDRESS OF item`).
    AddressOf(HirPlace),
    /// Stored 8-byte pointer value loaded from another pointer [`HirPlace`].
    PointerPlace(HirPlace),
    /// Resolved subprogram/entry function address (`SET prog-ptr TO ENTRY / ADDRESS OF PROGRAM expr`).
    Entry(HirExpr),
    /// Runtime address of a file connector's 216-byte `FCD3` register (`ADDRESS OF FH--FCD OF file`).
    FileFhFcd(FileConnectorId),
    /// Runtime address of a file connector's `KDB` key-definition block (`ADDRESS OF FH--KEYDEF OF file`).
    FileFhKeydef(FileConnectorId),
    /// Byte-granular pointer arithmetic (`UP BY expr` / `DOWN BY expr`).
    StepBytes {
        /// Direction (`Up` vs `Down`).
        direction: HirStepDir,
        /// Byte delta expression.
        amount: HirExpr,
    },
}

/// Lowered specification for [`HirStmt::SetPointer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSetPointerSpec {
    /// Destination pointer place(s) or `ADDRESS OF` root slot(s).
    pub targets: Vec<HirPointerTarget>,
    /// Pointer value or step delta applied to each target.
    pub value: HirPointerValue,
    /// Source span.
    pub span: SourceSpan,
}

/// Allocation size and layout source for [`HirAllocateSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirAllocateSize {
    /// Character/byte count expression (`ALLOCATE expr CHARACTERS ...`).
    CharCount(HirExpr),
    /// `01`/`77` `BASED` root item (`ALLOCATE based-item ...`, updating `ADDRESS OF based-item`).
    BasedItem(DataItemId),
}

/// Initialization mode for [`HirAllocateSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirAllocateInit {
    /// Uninitialized allocation (ISO 2023 Rules 8–9: `default_byte`/`0x00` + `NULL` pointer leaves on `BasedItem`).
    Uninitialized,
    /// `INITIALIZED` allocation (ISO 2023 Rules 6–7: `default_byte`/`0x00` on `CharCount`, `VALUE`/default image on `BasedItem`).
    InitializedDefault,
    /// `INITIALIZED TO expr` (`GnuCOBOL` byte/pattern fill on `CharCount`).
    InitializedTo(HirExpr),
}

/// Lowered specification for [`HirStmt::Allocate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAllocateSpec {
    /// Byte count or `BASED` root item.
    pub size: HirAllocateSize,
    /// Initialization behavior.
    pub init: HirAllocateInit,
    /// Optional `RETURNING ptr` destination place.
    pub returning: Option<HirPlace>,
    /// Source span.
    pub span: SourceSpan,
}

/// Single release target inside [`HirStmt::Free`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirFreeTarget {
    /// `FREE based-item` or `FREE ADDRESS OF based-item` (frees heap block and resets base slot to `NULL`).
    BasedItem(DataItemId),
    /// `FREE ptr` (frees heap block and resets `ptr` to `NULL`).
    PointerPlace(HirPlace),
    /// `FREE dyn-tbl` (releases ISO-2014 dynamic-capacity table storage back to its `FROM` floor).
    DynamicTable(DataItemId),
}

/// Destination of [`HirAcceptSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirAcceptTarget {
    /// `ACCEPT OMITTED` (consumes input and discards value).
    Omitted,
    /// Addressable COBOL target place.
    Place(HirPlace),
}

/// Source register or stream of [`HirAcceptSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirAcceptSourceKind {
    /// `CONSOLE` / `SYSIN` (`0`).
    ConsoleLine,
    /// `DATE` (`YYMMDD`, `1`).
    DateYymmdd,
    /// `DATE YYYYMMDD` (`YYYYMMDD`, `2`).
    DateYyyymmdd,
    /// `DAY` (`YYDDD`, `3`).
    DayYyddd,
    /// `DAY YYYYDDD` (`YYYYDDD`, `4`).
    DayYyyyddd,
    /// `DAY-OF-WEEK` (`1..=7`, `5`).
    DayOfWeek,
    /// `TIME` (`HHMMSShh`, `6`).
    TimeStandard8,
    /// `TIME` under ACU dialect (`HHMMSSuuuuuu` when target > 8 bytes, `7`).
    TimeAcu12,
    /// `MICROSECOND-TIME` (`HHMMSSuuuuuu`, `8`).
    MicrosecondTime12,
    /// `ARGUMENT-NUMBER` (`9`).
    ArgumentNumber,
    /// `ARGUMENT-VALUE` (`10`).
    ArgumentValue,
    /// `COMMAND-LINE` (`11`).
    CommandLine,
    /// `ENVIRONMENT-NAME` (`12`).
    EnvironmentName,
    /// `ENVIRONMENT-VALUE` (`13`).
    EnvironmentValue,
    /// `STOP <literal>` interactive operator continuation/kill prompt (`14`, raises exception on `"KILL"`).
    OperatorStopPrompt,
}

/// Boxed payload of [`HirStmt::Accept`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAcceptSpec {
    /// Receiving place or `OMITTED`.
    pub target: HirAcceptTarget,
    /// Resolved `ACCEPT` source kind.
    pub source: HirAcceptSourceKind,
    /// `ON EXCEPTION` imperative body.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` imperative body.
    pub not_on_exception: Vec<HirStmt>,
    /// Source span.
    pub span: SourceSpan,
}

/// Delimiter rule on a [`HirStringSpec`] piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirStringDelim {
    /// `DELIMITED BY SIZE`.
    Size,
    /// `DELIMITED BY <expr>`.
    Pattern(HirExpr),
}

/// Boxed payload of [`HirStmt::StringVerb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirStringSpec {
    /// Ordered `(source_expr, delimiter)` pairs.
    pub pieces: Vec<(HirExpr, HirStringDelim)>,
    /// Destination `INTO` place.
    pub into: HirPlace,
    /// Optional 1-based `WITH POINTER` integer place.
    pub pointer: Option<HirPlace>,
    /// `ON OVERFLOW` imperative body.
    pub on_overflow: Vec<HirStmt>,
    /// `NOT ON OVERFLOW` imperative body.
    pub not_on_overflow: Vec<HirStmt>,
    /// Source span.
    pub span: SourceSpan,
}

/// Delimiter repetition rule in [`HirUnstringSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirUnstringMode {
    /// Single delimiter occurrence.
    Single,
    /// `ALL` contiguous repeated occurrences.
    AllRepeated,
}

/// Single `INTO` target slot in [`HirUnstringSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirUnstringTargetSpec {
    /// Destination `INTO` place.
    pub into: HirPlace,
    /// Optional `DELIMITER IN` place.
    pub delimiter_in: Option<HirPlace>,
    /// Optional `COUNT IN` integer place.
    pub count_in: Option<HirPlace>,
}

/// Boxed payload of [`HirStmt::Unstring`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirUnstringSpec {
    /// Inspected source place.
    pub source: HirPlace,
    /// Ordered `(mode, pattern_expr)` delimiters (empty when `DELIMITED BY` is omitted).
    pub delimiters: Vec<(HirUnstringMode, HirExpr)>,
    /// Ordered `INTO` target triplets.
    pub targets: Vec<HirUnstringTargetSpec>,
    /// Optional 1-based `WITH POINTER` integer place.
    pub pointer: Option<HirPlace>,
    /// Optional `TALLYING IN` integer accumulator place.
    pub tallying: Option<HirPlace>,
    /// `ON OVERFLOW` imperative body.
    pub on_overflow: Vec<HirStmt>,
    /// `NOT ON OVERFLOW` imperative body.
    pub not_on_overflow: Vec<HirStmt>,
    /// Source span.
    pub span: SourceSpan,
}

/// Match qualifier in [`HirInspectSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirInspectQualifier {
    /// `CHARACTERS`.
    Characters,
    /// `ALL`.
    All,
    /// `LEADING`.
    Leading,
    /// `FIRST`.
    First,
    /// `TRAILING`.
    Trailing,
}

/// Optional `AFTER INITIAL` / `BEFORE INITIAL` window on an `INSPECT` clause.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HirInspectWindow {
    /// Optional `AFTER INITIAL` pattern expression.
    pub after: Option<HirExpr>,
    /// Optional `BEFORE INITIAL` pattern expression.
    pub before: Option<HirExpr>,
}

/// Single `TALLYING` sub-clause inside [`HirInspectAction::TallyAndReplace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirInspectTallyClause {
    /// Index into `counters`.
    pub counter_idx: usize,
    /// Match qualifier.
    pub qualifier: HirInspectQualifier,
    /// Pattern expression (`None` when `Characters`).
    pub pattern: Option<HirExpr>,
    /// Window bounds.
    pub window: HirInspectWindow,
}

/// Single `REPLACING` sub-clause inside [`HirInspectAction::TallyAndReplace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirInspectReplaceClause {
    /// Match qualifier.
    pub qualifier: HirInspectQualifier,
    /// Pattern expression (`None` when `Characters`).
    pub pattern: Option<HirExpr>,
    /// Replacement (`BY`) expression.
    pub by: HirExpr,
    /// Window bounds.
    pub window: HirInspectWindow,
}

/// Boxed payload of [`HirInspectAction::Converting`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirInspectConvertSpec {
    /// Source character expression.
    pub from: HirExpr,
    /// Replacement character expression.
    pub to: HirExpr,
    /// Window bounds.
    pub window: HirInspectWindow,
}

/// Action body of [`HirInspectSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirInspectAction {
    /// Unified Format 1/2/3 `TALLYING` and/or `REPLACING` pass.
    TallyAndReplace {
        /// Distinct `TALLYING` counter places.
        counters: Vec<HirPlace>,
        /// Ordered `TALLYING` sub-clauses.
        tallies: Vec<HirInspectTallyClause>,
        /// Ordered `REPLACING` sub-clauses.
        replaces: Vec<HirInspectReplaceClause>,
    },
    /// Format 4 `CONVERTING from TO to` (also used for `TRANSFORM`).
    Converting(Box<HirInspectConvertSpec>),
}

/// Boxed payload of [`HirStmt::Inspect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirInspectSpec {
    /// Inspected target place.
    pub target: HirPlace,
    /// `TallyAndReplace` or `Converting` action.
    pub action: HirInspectAction,
    /// Source span.
    pub span: SourceSpan,
}

/// Single key descriptor inside [`HirSortTableSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSortTableKey {
    /// `Ascending` vs `Descending` comparison order.
    pub direction: HirSortDirection,
    /// Static byte offset of the key within a single table element (`0..stride`).
    pub rel_offset: u32,
    /// Static byte length of the key field.
    pub byte_len: u32,
    /// Key value [`HirType`] (algebraic numeric vs byte/collated character).
    pub ty: HirType,
}

/// Boxed payload of [`HirStmt::SortTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSortTableSpec {
    /// Base element-0 place of the sorted table (carrying any outer subscripts).
    pub table: HirPlace,
    /// Optional `DEPENDING ON` object [`DataItemId`] supplying dynamic element count.
    pub count_odo: Option<DataItemId>,
    /// Static maximum element count of the sorted dimension.
    pub max_count: u32,
    /// Single-element byte stride of the sorted dimension.
    pub stride: u32,
    /// Ordered comparison keys from major to minor.
    pub keys: Vec<HirSortTableKey>,
    /// Optional 256-byte non-numeric collation rank table.
    pub collating_ranks: Option<Vec<u8>>,
    /// Source span.
    pub span: SourceSpan,
}

/// Boxed payload of [`HirStmt::DivideRemainder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDivideRemainderSpec {
    /// Dividend expression.
    pub dividend: HirExpr,
    /// Divisor expression.
    pub divisor: HirExpr,
    /// Quotient target place and rounding mode.
    pub quotient: (HirPlace, HirRounding),
    /// Remainder target place (`rem = dividend - quotient * divisor`).
    pub remainder: HirPlace,
    /// Optional `ON SIZE ERROR` statements.
    pub on_size_error: Vec<HirStmt>,
    /// Optional `NOT ON SIZE ERROR` statements.
    pub not_on_size_error: Vec<HirStmt>,
    /// Source span.
    pub span: SourceSpan,
}

/// `WITH FILLER` mode on [`HirStmt::Initialize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirInitFiller {
    /// Exclude unnamed/`FILLER` items.
    ExcludeFiller,
    /// Include `FILLER` items (`WITH FILLER`).
    IncludeFiller,
}

/// `TO VALUE` mode on [`HirStmt::Initialize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirInitValueMode {
    /// Default category zero/space fill.
    DefaultCategory,
    /// Restore Data Division `VALUE` clauses across all categories (`ALL TO VALUE`), leaving unvalued items untouched.
    RestoreValue,
    /// Restore Data Division `VALUE` clauses and reset unvalued items to category defaults (`ALL TO VALUE THEN TO DEFAULT`).
    RestoreValueThenDefault,
    /// Restore Data Division `VALUE` clauses only for a single category (`<cat> TO VALUE`).
    RestoreCategory(DataCategory),
}

/// All eight ISO/IEC 1989:2023 rounding modes in [`HirStmt::AssignArith`] and [`HirStmt::DivideRemainder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirRounding {
    /// Truncate fractional excess (`TRUNCATION` or omitted `ROUNDED`).
    Truncate,
    /// Round to nearest; ties away from zero (default `ROUNDED` / `NEAREST-AWAY-FROM-ZERO`).
    NearestAwayFromZero,
    /// Round to nearest; ties to even digit (`NEAREST-EVEN`).
    NearestEven,
    /// Round to nearest; ties toward zero (`NEAREST-TOWARD-ZERO`).
    NearestTowardZero,
    /// Flag size error if any non-zero fractional digit is discarded (`PROHIBITED`).
    Prohibited,
    /// Round toward $+\infty$ (`TOWARD-GREATER`).
    TowardGreater,
    /// Round toward $-\infty$ (`TOWARD-LESSER`).
    TowardLesser,
    /// Round away from zero on any non-zero remainder (`AWAY-FROM-ZERO`).
    AwayFromZero,
}

/// Zoned overpunch & packed `IS NUMERIC` dialect convention on [`HirProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirSignConvention {
    /// `GnuCOBOL` / `gcobol` ASCII overpunch (`'p'..'y'`) and strict `COMP-3` sign check.
    AsciiGnu,
    /// COBOL-85 / `-fsign=ebcdic` overpunch (`'{'`/`'}'`/`'A'..'R'`) with `GnuCOBOL` `COMP-3` check.
    EbcdicOverpunch,
    /// IBM mainframe EBCDIC-mapped overpunch + permissive `0x0A..=0x0F` signed `COMP-3` check.
    IbmMainframe,
    /// Micro Focus ASCII overpunch + strict odd-digit `COMP-6` leading-zero `IS NUMERIC` check.
    MicroFocus,
    /// Native `-finternal-ebcdic` storage (`0x40` space, `0xF0..=0xF9` unsigned, `0xC0..=0xC9` `+`, `0xD0..=0xD9` `-`).
    EbcdicNative,
}

/// Runtime internal character encoding on [`HirProgramFormatting`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirInternalCharset {
    /// Native ASCII / UTF-8-compatible single-byte storage (`0x20` space).
    #[default]
    Ascii,
    /// Native `-finternal-ebcdic` single-byte storage (`0x40` space).
    Ebcdic,
}

/// Numeric `DISPLAY` width style on [`HirProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDisplayStyle {
    /// ISO / `gcobol` `PICTURE`-digit width (`PIC 999 COMP-5` -> 3 digits).
    IsoPicWidth,
    /// `GnuCOBOL` `pretty-display: yes` (`PIC` width on `BINARY`, hardware width on `COMP-5`).
    GnuPrettyWidth,
    /// `GnuCOBOL` `pretty-display: no` / `-fnotrunc` (hardware width on all binary fields, raw zoned bytes).
    GnuHardwareWidth,
}

/// Per-program `SPECIAL-NAMES` and dialect formatting configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirProgramFormatting {
    /// Active decimal point byte (`b'.'` or `b','` under `DECIMAL-POINT IS COMMA`).
    pub decimal_char: u8,
    /// Active currency symbol (`'$'` by default).
    pub currency_symbol: char,
    /// Zoned & packed sign convention.
    pub sign_convention: HirSignConvention,
    /// Numeric `DISPLAY` formatting style.
    pub display_style: HirDisplayStyle,
    /// Optional `-fdefaultbyte` fill byte (`0..=255`) for uninitialized storage and `ALLOCATE`.
    pub default_byte: Option<u8>,
    /// Active internal single-byte charset (`Ascii` vs `Ebcdic`).
    pub internal_charset: HirInternalCharset,
    /// Target CPU native memory byte order (`Little` vs `Big` on `s390x`/`powerpc64`).
    pub target_endianness: TargetEndianness,
}

impl Default for HirProgramFormatting {
    /// Returns default ASCII `GnuCOBOL` `.`/`$` formatting settings.
    fn default() -> Self {
        Self {
            decimal_char: b'.',
            currency_symbol: '$',
            sign_convention: HirSignConvention::AsciiGnu,
            display_style: HirDisplayStyle::GnuPrettyWidth,
            default_byte: None,
            internal_charset: HirInternalCharset::Ascii,
            target_endianness: TargetEndianness::default(),
        }
    }
}

/// Output device selector on [`HirStmt::Display`] and [`HirStmt::DisplayGuarded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDisplayDevice {
    /// Standard output (`SYSOUT` / `CONSOLE`).
    Stdout,
    /// Standard error (`SYSERR` / `STDERR`).
    Stderr,
    /// Printer stream (`PRINTER` / `SYSLST`, routed via `COB_DISPLAY_PRINT_PIPE` / `COB_DISPLAY_PRINT_FILE`).
    Printer,
    /// Card punch stream (`SYSPUNCH` / `SYSPCH`, routed via `COB_DISPLAY_PUNCH_FILE`).
    Syspunch,
}

/// Line advancing mode on [`HirStmt::Display`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirAdvancing {
    /// Append trailing newline.
    AdvanceLine,
    /// Suppress trailing newline (`WITH NO ADVANCING`).
    NoAdvancing,
}

/// Loop termination check position in [`HirStmt::Loop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirLoopTest {
    /// `WITH TEST BEFORE`.
    Before,
    /// `WITH TEST AFTER`.
    After,
}

/// Return termination mode in [`HirStmt::Return`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirReturnMode {
    /// Terminate entire run unit (`STOP RUN`).
    StopRun,
    /// Return to caller or OS (`GOBACK` / `EXIT FUNCTION`).
    Goback,
    /// Return to caller when inside a `CALL`ed subprogram; no-op in main (`EXIT PROGRAM`).
    ExitProgram,
}

/// Distinguishes a `SECTION` entry block from a named paragraph block in [`HirParagraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirProcKind {
    /// Named paragraph (`PARA-1.`).
    Paragraph,
    /// Section header (`SEC-1 SECTION.`).
    SectionHeader,
}

/// Variably-located sibling offset mode on [`HirProgram`] (`odoslide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirOdoSlideMode {
    /// Standard ISO / Micro Focus / `GnuCOBOL` fixed maximum offsets (`odoslide: no`).
    FixedOffsets,
    /// IBM `ODOSLIDE` sliding offsets after preceding `OCCURS DEPENDING ON` tables (`odoslide: yes`).
    SlideOffsets,
}

/// Out-of-line `PERFORM` frame return discipline on [`HirProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirPerformStyle {
    /// ISO stack-disciplined `PERFORM` return (`PerformStack`).
    IsoStack,
    /// IBM OS/VS continuation-slot return (`PerformContinuationSlot`).
    OsVsContinuation,
}

/// Program recursion attribute (`PROGRAM-ID. name IS RECURSIVE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirRecursivity {
    /// Standard non-recursive program.
    NonRecursive,
    /// `IS RECURSIVE` program.
    Recursive,
}

/// Program initial-state attribute (`PROGRAM-ID. name IS INITIAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirInitialState {
    /// Retain `WORKING-STORAGE` and `ALTER` slots across calls.
    RetainStorage,
    /// Reset `WORKING-STORAGE` and `ALTER` slots on every entry (`IS INITIAL`).
    ResetInitial,
}

/// Resolved 256-byte ordinal rank table for a `SPECIAL-NAMES. ALPHABET` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAlphabetTable {
    /// Alphabet identifier symbol.
    pub name: SymbolId,
    /// 256-entry byte-to-rank weight table (`ranks[byte]` gives collation rank `0..=255`).
    pub ranks: Vec<u8>,
}

/// Resolved 256-bit character membership bitmap for a `SPECIAL-NAMES. CLASS` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirCustomClass {
    /// Custom class identifier symbol.
    pub name: SymbolId,
    /// 256-bit lookup table (`(bitmap[byte >> 3] >> (byte & 7)) & 1 == 1`).
    pub bitmap: [u8; 32],
}

/// Resolved `SPECIAL-NAMES. SWITCH-n` declaration on [`HirProgram`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirSwitchSpec {
    /// Zero-based switch index (`0..=36`).
    pub index: u8,
    /// Optional user mnemonic for `SET mnemonic TO ON / OFF`.
    pub mnemonic: Option<SymbolId>,
    /// Optional `ON STATUS IS cond` symbol.
    pub on_cond: Option<SymbolId>,
    /// Optional `OFF STATUS IS cond` symbol.
    pub off_cond: Option<SymbolId>,
}

/// Resolved executable paragraph or section entry block in [`HirProgram`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirParagraph {
    /// Unique procedure handle.
    pub id: ProcedureId,
    /// Paragraph or section name symbol.
    pub name: SymbolId,
    /// `Paragraph` vs `SectionHeader`.
    pub kind: HirProcKind,
    /// COBOL-85 section segment priority (`0..=99`; `0` when unsectioned or omitted).
    pub segment_priority: u8,
    /// Inclusive final `ProcedureId` of the enclosing `SECTION` (or `id` when unsectioned).
    pub section_end: ProcedureId,
    /// Lowered statements.
    pub statements: Vec<HirStmt>,
    /// Source span.
    pub span: SourceSpan,
}

/// Parameter passing convention (`BY REFERENCE`, `BY CONTENT`, `BY VALUE`) in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirPassingMode {
    /// Pass address of storage (`BY REFERENCE`, default).
    ByReference,
    /// Pass address of temporary copy (`BY CONTENT`).
    ByContent,
    /// Pass scalar value (`BY VALUE`).
    ByValue,
}

/// Formal parameter optionality in `PROCEDURE DIVISION USING [OPTIONAL] param`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirParamOptionality {
    /// Argument must be supplied (`EC-PROGRAM-ARG-OMITTED` otherwise).
    Required,
    /// Caller may pass `OMITTED` (`IS OMITTED` testable).
    Optional,
}

/// Source clause of a formal parameter on `PROCEDURE DIVISION` (`USING` vs `CHAINING`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirParamSource {
    /// `PROCEDURE DIVISION USING ...` (`LINKAGE SECTION` parameter).
    Using,
    /// `PROCEDURE DIVISION CHAINING ...` (command-line argument copied into `WORKING-STORAGE`).
    Chaining,
}

/// Actual argument passing convention in [`HirCallSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirCallArg {
    /// `OMITTED` parameter (passes null pointer and size `0`).
    Omitted,
    /// `BY REFERENCE` addressable data item.
    ByReference(HirPlace),
    /// `BY CONTENT` copied expression or literal.
    ByContent(HirExpr),
    /// `BY VALUE` scalar or pointer value expression.
    ByValue(HirExpr),
}

/// `RETURNING` / `GIVING` disposition in [`HirCallSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirCallReturning {
    /// No `RETURNING` clause (`RETURN-CODE` updated normally).
    ImplicitReturnCode,
    /// `RETURNING OMITTED` / `RETURNING NOTHING` (caller `RETURN-CODE` preserved).
    Omitted,
    /// `RETURNING target` (stores callee `i32` return value into `target`).
    Place(HirPlace),
}

/// Boxed payload of [`HirStmt::Call`] (`Milestone M11`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirCallSpec {
    /// Callee literal, alphanumeric identifier, or `PROGRAM-POINTER` expression.
    pub callee: HirExpr,
    /// Ordered `USING` arguments.
    pub args: Vec<HirCallArg>,
    /// `RETURNING` disposition.
    pub returning: HirCallReturning,
    /// `ON EXCEPTION` / `ON OVERFLOW` handler body.
    pub on_exception: Vec<HirStmt>,
    /// `NOT ON EXCEPTION` / `NOT ON OVERFLOW` handler body.
    pub not_on_exception: Vec<HirStmt>,
    /// Statement source span.
    pub span: SourceSpan,
}

/// Length variability of a formal `LINKAGE` parameter (`Fixed` vs `PIC X ANY LENGTH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirParamLengthMode {
    /// Fixed static byte size.
    Fixed,
    /// `ANY LENGTH` — inherits dynamic byte length from caller argument metadata.
    AnyLength,
}

/// Resolved formal parameter in `PROCEDURE DIVISION USING ...`, `CHAINING ...`, or `ENTRY ... USING ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirUsingParam {
    /// `USING` vs `CHAINING` binding source.
    pub source: HirParamSource,
    /// Parameter passing convention.
    pub mode: HirPassingMode,
    /// Required vs `OPTIONAL`.
    pub optionality: HirParamOptionality,
    /// Fixed vs `ANY LENGTH` dynamic sizing.
    pub length_mode: HirParamLengthMode,
    /// Resolved `LINKAGE` or `WORKING-STORAGE` root [`DataItemId`].
    pub item: DataItemId,
    /// Source span.
    pub span: SourceSpan,
}

/// Global vs local visibility of a [`HirDeclarativeRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirGlobalFlag {
    /// Visible only within the declaring compilation unit.
    Local,
    /// `USE GLOBAL` — inherited by contained nested programs.
    Global,
}

/// File identity key matched by a `USE AFTER ERROR PROCEDURE ON file-name` rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HirDeclarativeFileKey {
    /// Unit-scoped (or `GLOBAL`) file connector `(owner_unit, owner_fc)`.
    UnitOwned(ProgramUnitId, FileConnectorId),
    /// `FD ... EXTERNAL` file connector name.
    External(String),
}

/// Trigger condition of a [`HirDeclarativeRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirDeclarativeTrigger {
    /// `USE AFTER ERROR PROCEDURE ON file-1 ...`.
    Files(Vec<HirDeclarativeFileKey>),
    /// `USE AFTER ERROR PROCEDURE ON {INPUT | OUTPUT | I-O | EXTEND}`.
    OpenMode(HirOpenMode),
}

/// Resolved `USE [GLOBAL] AFTER STANDARD {ERROR | EXCEPTION} PROCEDURE` rule on [`HirProgram`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDeclarativeRule {
    /// Reference to the declarative section procedures.
    pub target: HirDeclRef,
    /// Local vs `GLOBAL` inheritance flag.
    pub visibility: HirGlobalFlag,
    /// File or open-mode trigger condition.
    pub trigger: HirDeclarativeTrigger,
}

/// Unit-level `OPTIONS. ARITHMETIC IS ...` intermediate precision mode on [`HirProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirArithmeticMode {
    /// Dialect / native intermediate arithmetic (`NATIVE` or omitted).
    #[default]
    Native,
    /// ISO-2002 `ARITHMETIC IS STANDARD` (32+ decimal digit fixed-point with nearest-away-from-zero quotient rounding).
    Standard,
    /// ISO-2002 `ARITHMETIC IS STANDARD-BINARY` (IEEE-754 binary floating-point intermediates).
    StandardBinary,
    /// ISO-2014 `ARITHMETIC IS STANDARD-DECIMAL` (34-digit IEEE 754-2008 decimal floating-point intermediates).
    StandardDecimal,
}

/// Resolved `PROGRAM-ID` unit in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirProgram {
    /// Unique unit handle.
    pub id: ProgramUnitId,
    /// Lexical scope ID.
    pub scope: ScopeId,
    /// Program name symbol.
    pub name: SymbolId,
    /// Program-level `SPECIAL-NAMES` and dialect formatting rules.
    pub formatting: HirProgramFormatting,
    /// Unit-level `OPTIONS. ARITHMETIC` intermediate precision mode.
    pub arithmetic_mode: HirArithmeticMode,
    /// Out-of-line `PERFORM` return discipline (`IsoStack` vs `OsVsContinuation`).
    pub perform_style: HirPerformStyle,
    /// COBOL-85 `SEGMENT-LIMIT` (`1..=50`; defaults to `50`).
    pub segment_limit: u8,
    /// Variably-located ODO offset mode (`FixedOffsets` vs `SlideOffsets`).
    pub odo_slide: HirOdoSlideMode,
    /// Program recursion mode (`NonRecursive` vs `Recursive`).
    pub recursivity: HirRecursivity,
    /// Program initial-state mode (`RetainStorage` vs `ResetInitial`).
    pub initial_state: HirInitialState,
    /// Declared `SPECIAL-NAMES. ALPHABET` collation rank tables.
    pub alphabets: Vec<HirAlphabetTable>,
    /// Optional active `PROGRAM COLLATING SEQUENCE` index into `alphabets`.
    pub collating_sequence: Option<usize>,
    /// Declared `SPECIAL-NAMES. CLASS` 256-bit membership bitmaps.
    pub custom_classes: Vec<HirCustomClass>,
    /// Declared `SPECIAL-NAMES. SWITCH-0..36` bindings.
    pub switches: Vec<HirSwitchSpec>,
    /// Resolved file connectors.
    pub files: Vec<HirFileConnector>,
    /// Resolved Data Division items (indexed by local order).
    pub data_items: Vec<HirDataItem>,
    /// Multi-occurrence table-format `VALUES` lists indexed by [`DataItemId`].
    pub table_init_values: std::collections::BTreeMap<DataItemId, Vec<HirConstValue>>,
    /// ISO 2023 `PICTURE L` items mapping item [`DataItemId`] to `(depending_on_item_id, filler_ordinal_1based)`.
    pub pic_l_depending: std::collections::BTreeMap<DataItemId, (DataItemId, u32)>,
    /// Resolved level-`88` condition definitions.
    pub conditions_88: Vec<HirCondition88>,
    /// Resolved `RD` report handles.
    pub reports: Vec<(ReportId, SymbolId)>,
    /// Resolved `COMMUNICATION SECTION` `CD` descriptors.
    pub comm_cds: Vec<HirCommCd>,
    /// Lowered Milestone M18 declarative report plans.
    pub report_plans: Vec<HirReportPlan>,
    /// Lowered Milestone M19 addressable screen plans.
    pub screen_plans: Vec<HirScreenPlan>,
    /// Lowered Milestone M19 `CURSOR` and `CRT STATUS` special-register bindings.
    pub screen_special_regs: HirScreenSpecialRegs,
    /// Resolved `PROCEDURE DIVISION USING` / `CHAINING` formal parameters.
    pub using_params: Vec<HirUsingParam>,
    /// Optional resolved `PROCEDURE DIVISION RETURNING` target item.
    pub returning_item: Option<DataItemId>,
    /// Entry statements before the first named paragraph.
    pub entry_statements: Vec<HirStmt>,
    /// Ordered resolved paragraphs and sections (normal procedures followed by declarative procedures).
    pub procedures: Vec<HirParagraph>,
    /// Exclusive upper `ProcedureId` limit for sequential `PROCEDURE DIVISION` fallthrough (`Some(first_decl_pid)` when declaratives exist).
    pub fallthrough_limit_pid: Option<ProcedureId>,
    /// Active (local + inherited `GLOBAL`) file `DECLARATIVES` rules.
    pub declaratives: Vec<HirDeclarativeRule>,
    /// Contained nested programs.
    pub nested: Vec<Self>,
    /// Source span.
    pub span: SourceSpan,
}

/// Resolved `FUNCTION-ID` User-Defined Function in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFunction {
    /// Internal function name symbol.
    pub name: SymbolId,
    /// External linkage symbol (`AS "ext"` if present, else canonical uppercase `name`).
    pub external_name: SymbolId,
    /// Backing program-like frame & body.
    pub body: HirProgram,
}

/// Compile-time `SOURCE-COMPUTER ... WITH DEBUGGING MODE` status on [`HirM13UnitSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDebugCompileMode {
    /// `WITH DEBUGGING MODE` omitted (declarative `USE FOR DEBUGGING` sections dormant at runtime).
    Disabled,
    /// `WITH DEBUGGING MODE` enabled (gated at runtime by `COB_SET_DEBUG` / active debug flag).
    WithDebuggingMode,
}

/// Resolved `USE [GLOBAL] AFTER EXCEPTION {CONDITION ec-name | OBJECT class-name}` rule on [`HirM13UnitSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirEcDeclarativeRule {
    /// Declarative section procedure range.
    pub target: HirDeclRef,
    /// Local vs `GLOBAL` visibility.
    pub visibility: HirGlobalFlag,
    /// Matched `ExceptionCode::to_abi_id()` codes (`0` = `EC-ALL`, category codes match descendants with lower specificity than leaf codes).
    pub ec_codes: Vec<u16>,
    /// Matched uppercase OO external class/interface names (`USE AFTER EXCEPTION OBJECT class-name`).
    pub oo_exception_classes: Vec<String>,
}

/// Per-unit Milestone M13 exception-declarative and NIST `DB` debug metadata stored on [`HirModule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirM13UnitSpec {
    /// Owning `ProgramUnitId`.
    pub unit_id: ProgramUnitId,
    /// `WITH DEBUGGING MODE` compile-time status.
    pub debugging_mode: HirDebugCompileMode,
    /// Synthesized `01 DEBUG-ITEM` root `DataItemId` when `USE FOR DEBUGGING` or `DEBUG-ITEM` is used.
    pub debug_item: Option<DataItemId>,
    /// Active (local + inherited `GLOBAL`) `EC-*` exception declarative rules.
    pub ec_declaratives: Vec<HirEcDeclarativeRule>,
    /// Resolved `USE FOR DEBUGGING ON file-name` hooks `(file_id, decl_ref)`.
    pub file_debug_hooks: Vec<(FileConnectorId, HirDeclRef)>,
}

/// Resolved OO `CLASS-ID` or `INTERFACE-ID` metadata in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirClass {
    /// Class or interface name symbol.
    pub name: SymbolId,
    /// Superclasses / superinterfaces.
    pub inherits: Vec<SymbolId>,
    /// Lowered factory & instance method bodies.
    pub methods: Vec<HirProgram>,
    /// Optional Milestone M20 runtime OO class descriptor (`Some` for `CLASS-ID`, `None` for `INTERFACE-ID`).
    pub oo_spec: Option<HirOoClassSpec>,
    /// Source span.
    pub span: SourceSpan,
}

/// Complete lowered High-Level IR module for a compilation group.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HirModule {
    /// Target pointer, `INDEX`, and `OBJECT REFERENCE` byte width (`Bytes4` on `wasm32-*`, `Bytes8` on 64-bit targets).
    pub pointer_width: PointerByteWidth,
    /// Target CPU native memory byte order (`Little` vs `Big` on `s390x`/`powerpc64`).
    pub target_endianness: TargetEndianness,
    /// Top-level `PROGRAM-ID` units.
    pub programs: Vec<HirProgram>,
    /// Top-level `FUNCTION-ID` units.
    pub functions: Vec<HirFunction>,
    /// Top-level OO `CLASS-ID` and `INTERFACE-ID` units.
    pub classes: Vec<HirClass>,
    /// Per-unit Milestone M13 exception & NIST `DB` debug specifications.
    pub m13_units: Vec<HirM13UnitSpec>,
}

/// Typestate-verified wrapper guaranteeing a [`HirModule`] passed `coblang-sema` without hard errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHirModule(pub HirModule);
