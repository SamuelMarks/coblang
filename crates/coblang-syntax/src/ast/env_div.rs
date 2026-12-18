//! Typed AST nodes for the COBOL `ENVIRONMENT DIVISION` (`CONFIGURATION` and `INPUT-OUTPUT` sections).

use coblang_common::{FileLockBatchHint, SourceSpan, SymbolId};

/// Compile-time `WITH DEBUGGING MODE` setting on `SOURCE-COMPUTER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebuggingMode {
    /// Debugging sections and `'D'` indicator hooks disabled.
    Disabled,
    /// `WITH DEBUGGING MODE` active.
    Enabled,
}

/// Decimal separator convention declared in `SPECIAL-NAMES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecimalPointKind {
    /// Standard period `.` decimal point.
    Period,
    /// European comma `,` decimal point (`DECIMAL-POINT IS COMMA`).
    Comma,
}

/// Single `CURRENCY SIGN IS lit [WITH PICTURE SYMBOL sym]` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencySignSpec {
    /// Displayed currency string symbol (e.g. `"EUR"` or `"$"`).
    pub sign_literal: SymbolId,
    /// Single-character `PICTURE` symbol (defaults to `sign_literal` when 1 char).
    pub picture_symbol: Option<SymbolId>,
    /// Optional source span of the `PICTURE SYMBOL` literal token.
    pub picture_symbol_span: Option<SourceSpan>,
    /// Source span of the clause.
    pub span: SourceSpan,
}

/// Strongly-typed atom inside `SPECIAL-NAMES` `ALPHABET` and `CLASS` specifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecialNamesAtom {
    /// Quoted character string literal bytes (`'0'`, `"ABC"`).
    StringBytes(Vec<u8>),
    /// Raw hexadecimal character literal bytes (`X"00"`, `X"C1"`) bypassing source-to-exec translation.
    RawHexBytes(Vec<u8>),
    /// 1-based ordinal integer token (`1`..`256`, e.g. `66` -> `'A'`).
    OrdinalOneBased(SymbolId),
    /// Figurative constant or syntax keyword (`SPACE`, `ZERO`, `THRU`, `ALSO`, ...).
    Word(SymbolId),
}

/// Kind of `ALPHABET name IS ...` collating sequence definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlphabetKind {
    /// Host native collating sequence (`NATIVE`).
    Native,
    /// ISO 646 / ASCII sequence (`STANDARD-1`).
    Standard1,
    /// ISO 646 international sequence (`STANDARD-2`).
    Standard2,
    /// EBCDIC collating sequence (`EBCDIC`).
    Ebcdic,
    /// Explicit character/ordinal sequence (`literal [THRU literal | ALSO literal ...]`).
    Custom(Vec<SpecialNamesAtom>),
}

/// Character repertoire domain of an `ALPHABET` declaration (`ALPHANUMERIC` vs `NATIONAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlphabetDomain {
    /// Default single-byte alphanumeric `ALPHABET`.
    #[default]
    Alphanumeric,
    /// `ALPHABET ... [FOR] NATIONAL` declaration.
    National,
}

/// `ALPHABET name [FOR NATIONAL] IS ...` declaration in `SPECIAL-NAMES`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlphabetDecl {
    /// Alphabet name.
    pub name: SymbolId,
    /// Character repertoire domain (`Alphanumeric` vs `National`).
    pub domain: AlphabetDomain,
    /// Span of the first literal whose prefix conflicts with `domain`, if any.
    pub mismatched_literal_span: Option<SourceSpan>,
    /// Alphabet definition kind.
    pub kind: AlphabetKind,
    /// Source span.
    pub span: SourceSpan,
}

/// `SYMBOLIC CHARACTERS name ... ARE ordinal ... [IN alphabet]` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolicCharDecl {
    /// Declared symbolic character constant names.
    pub names: Vec<SymbolId>,
    /// Corresponding 1-based ordinal integer tokens.
    pub ordinals: Vec<SymbolId>,
    /// Optional target `ALPHABET` name.
    pub alphabet: Option<SymbolId>,
    /// Source span.
    pub span: SourceSpan,
}

/// Single character or inclusive range inside `CLASS name IS ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassRange {
    /// Start literal or constant atom.
    pub low: SpecialNamesAtom,
    /// Optional inclusive end atom (`THRU` / `THROUGH`).
    pub high: Option<SpecialNamesAtom>,
}

/// User-defined character `CLASS name IS ...` declaration in `SPECIAL-NAMES`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassDecl {
    /// Class condition name.
    pub name: SymbolId,
    /// Allowed character literals and ranges.
    pub ranges: Vec<ClassRange>,
    /// Optional `IN alphabet` reference.
    pub alphabet: Option<SymbolId>,
    /// Source span.
    pub span: SourceSpan,
}

/// Polarity of a switch status subclause (`ON STATUS` vs `OFF STATUS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchClauseKind {
    /// `ON [STATUS] [IS] cond-name`.
    On,
    /// `OFF [STATUS] [IS] cond-name`.
    Off,
}

/// External hardware/software switch binding (`SWITCH-0 IS sw ON STATUS IS on-cond OFF STATUS IS off-cond`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchDecl {
    /// System switch name (e.g. `SWITCH-0`, `UPSI-0`).
    pub system_name: SymbolId,
    /// Optional user mnemonic name.
    pub mnemonic: Option<SymbolId>,
    /// Optional condition-name for `ON` state.
    pub on_condition: Option<SymbolId>,
    /// Optional condition-name for `OFF` state.
    pub off_condition: Option<SymbolId>,
    /// Ordered `(SwitchClauseKind, SourceSpan)` records of all `ON`/`OFF` subclauses.
    pub status_clauses: Vec<(SwitchClauseKind, SourceSpan)>,
    /// Source span.
    pub span: SourceSpan,
}

/// Mnemonic binding for an I/O device or console (`SYSERR IS ERR-OUT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMnemonicDecl {
    /// System device identifier (`CONSOLE`, `SYSIN`, `SYSOUT`, `SYSERR`, `C01`..`C12`).
    pub system_device: SymbolId,
    /// User-defined mnemonic name.
    pub mnemonic: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// `LOCALE mnemonic-name IS literal` declaration in `SPECIAL-NAMES`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleDecl {
    /// Declared locale mnemonic name.
    pub mnemonic: SymbolId,
    /// Underlying locale identifier symbol (e.g. `"de_DE"`).
    pub locale_name: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// `XML-SCHEMA mnemonic-name [IS] external-file-or-ddname` declaration in `SPECIAL-NAMES` (`Phase G5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlSchemaDecl {
    /// Declared `XML-SCHEMA` mnemonic name referenced by `XML PARSE ... VALIDATING WITH`.
    pub mnemonic: SymbolId,
    /// Underlying external schema filename or `DDname` symbol.
    pub target: SymbolId,
    /// Source span.
    pub span: SourceSpan,
}

/// Console display mode in `SPECIAL-NAMES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsoleMode {
    /// Standard stream I/O.
    StandardStream,
    /// `CONSOLE IS CRT` TUI mode.
    ConsoleIsCrt,
}

/// `SPECIAL-NAMES. SYMBOLIC CONSTANT name [IS] literal` declaration (`syn_misc/0102`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolicConstantDecl {
    /// Declared symbolic constant name.
    pub name: SymbolId,
    /// Constant literal value (`Integer`, `Decimal`, or `String`).
    pub value: crate::ast::data_div::ValueAtom,
    /// Clause source span.
    pub span: SourceSpan,
}

/// `SPECIAL-NAMES.` paragraph AST node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialNamesParagraph {
    /// Decimal-point character convention (`Period` or `Comma`).
    pub decimal_point: DecimalPointKind,
    /// Declared currency sign specifications.
    pub currency_signs: Vec<CurrencySignSpec>,
    /// Declared `ALPHABET` tables.
    pub alphabets: Vec<AlphabetDecl>,
    /// Declared `SYMBOLIC CHARACTERS`.
    pub symbolic_chars: Vec<SymbolicCharDecl>,
    /// Declared `SYMBOLIC CONSTANT` entries.
    pub symbolic_constants: Vec<SymbolicConstantDecl>,
    /// Declared `CLASS` character sets.
    pub classes: Vec<ClassDecl>,
    /// Declared switch mnemonics and status conditions.
    pub switches: Vec<SwitchDecl>,
    /// Declared device mnemonics.
    pub devices: Vec<DeviceMnemonicDecl>,
    /// Declared `LOCALE` mnemonics.
    pub locales: Vec<LocaleDecl>,
    /// Declared `XML-SCHEMA` mnemonics (`Phase G5`).
    pub xml_schemas: Vec<XmlSchemaDecl>,
    /// Optional `CRT STATUS IS data-name` target.
    pub crt_status: Option<SymbolId>,
    /// Optional source span of the `CRT STATUS` target identifier.
    pub crt_status_span: Option<SourceSpan>,
    /// Optional `CURSOR IS data-name` target.
    pub cursor: Option<SymbolId>,
    /// Optional source span of the `CURSOR` target identifier.
    pub cursor_span: Option<SourceSpan>,
    /// `CONSOLE IS CRT` setting.
    pub console_mode: ConsoleMode,
}

impl Default for SpecialNamesParagraph {
    /// Returns an empty `SPECIAL-NAMES` paragraph with standard period decimal point.
    fn default() -> Self {
        Self {
            decimal_point: DecimalPointKind::Period,
            currency_signs: Vec::new(),
            alphabets: Vec::new(),
            symbolic_chars: Vec::new(),
            symbolic_constants: Vec::new(),
            classes: Vec::new(),
            switches: Vec::new(),
            devices: Vec::new(),
            locales: Vec::new(),
            xml_schemas: Vec::new(),
            crt_status: None,
            crt_status_span: None,
            cursor: None,
            cursor_span: None,
            console_mode: ConsoleMode::StandardStream,
        }
    }
}

/// Intrinsic function unqualified import policy in `REPOSITORY.`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum IntrinsicImportPolicy {
    /// Intrinsics require explicit `FUNCTION` keyword.
    #[default]
    ExplicitOnly,
    /// `FUNCTION ALL INTRINSIC` active.
    AllIntrinsic,
    /// Specific intrinsic names imported without `FUNCTION` keyword.
    SpecificIntrinsics(Vec<SymbolId>),
}

/// Parameterized generic expansion clause (`EXPANDS template-name USING arg-1 ...`) in `REPOSITORY.`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryExpandsSpec {
    /// Generic class or interface template symbol.
    pub template_name: SymbolId,
    /// Concrete type/class/interface argument symbols supplied in `USING ...`.
    pub using_args: Vec<SymbolId>,
    /// Clause source span.
    pub span: SourceSpan,
}

/// `REPOSITORY.` paragraph AST node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepositoryParagraph {
    /// Intrinsic bare-call import policy.
    pub intrinsics: IntrinsicImportPolicy,
    /// Explicit `(name, span)` pairs recorded from `FUNCTION ... INTRINSIC`.
    pub intrinsic_spans: Vec<(SymbolId, SourceSpan)>,
    /// Imported user-defined `FUNCTION` names (`internal_name`, optional `external_alias`).
    pub functions: Vec<(SymbolId, Option<SymbolId>)>,
    /// Source spans parallel to `functions`.
    pub function_spans: Vec<SourceSpan>,
    /// Imported `PROGRAM` prototypes (`internal_name`, optional `external_alias`, `span`).
    pub programs: Vec<(SymbolId, Option<SymbolId>, SourceSpan)>,
    /// Imported `CLASS` names (`internal_name`, optional `external_alias`).
    pub classes: Vec<(SymbolId, Option<SymbolId>)>,
    /// Source spans parallel to `classes`.
    pub class_spans: Vec<SourceSpan>,
    /// Optional `EXPANDS ... USING ...` generic instantiations parallel to `classes`.
    pub class_expands: Vec<Option<RepositoryExpandsSpec>>,
    /// Imported `INTERFACE` names (`internal_name`, optional `external_alias`).
    pub interfaces: Vec<(SymbolId, Option<SymbolId>)>,
    /// Source spans parallel to `interfaces`.
    pub interface_spans: Vec<SourceSpan>,
    /// Optional `EXPANDS ... USING ...` generic instantiations parallel to `interfaces`.
    pub interface_expands: Vec<Option<RepositoryExpandsSpec>>,
    /// Optional closing period or clause-end span of the `REPOSITORY.` paragraph.
    pub terminator_span: Option<SourceSpan>,
}

/// `CONFIGURATION SECTION.` AST node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationSection {
    /// Optional `SOURCE-COMPUTER` name.
    pub source_computer: Option<SymbolId>,
    /// `WITH DEBUGGING MODE` state.
    pub debugging_mode: DebuggingMode,
    /// Optional `OBJECT-COMPUTER` name.
    pub object_computer: Option<SymbolId>,
    /// Optional COBOL-85 `SEGMENT-LIMIT IS priority-number` (`1..=49`).
    pub segment_limit: Option<u8>,
    /// Optional `PROGRAM COLLATING SEQUENCE IS alphabet-name`.
    pub program_collating_sequence: Option<SymbolId>,
    /// Source span of the `PROGRAM COLLATING SEQUENCE` alphabet token, if specified.
    pub program_collating_span: Option<SourceSpan>,
    /// Source spans of `NATIONAL` collating sequence clauses in `OBJECT-COMPUTER`.
    pub national_collating_spans: Vec<SourceSpan>,
    /// Parsed `SPECIAL-NAMES.` declarations.
    pub special_names: SpecialNamesParagraph,
    /// Parsed `REPOSITORY.` declarations.
    pub repository: RepositoryParagraph,
}

impl Default for ConfigurationSection {
    /// Returns an empty default `CONFIGURATION SECTION`.
    fn default() -> Self {
        Self {
            source_computer: None,
            debugging_mode: DebuggingMode::Disabled,
            object_computer: None,
            segment_limit: None,
            program_collating_sequence: None,
            program_collating_span: None,
            national_collating_spans: Vec::new(),
            special_names: SpecialNamesParagraph::default(),
            repository: RepositoryParagraph::default(),
        }
    }
}

/// Whether a `SELECT` file is `OPTIONAL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectOptionality {
    /// File must exist on `OPEN INPUT` (`"35"` otherwise).
    Required,
    /// `SELECT OPTIONAL` (`"05"` when absent).
    Optional,
}

/// Target binding of an `ASSIGN TO ...` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignTarget {
    /// String literal path (`ASSIGN TO "myfile.dat"`).
    Literal(SymbolId),
    /// Unquoted identifier or external name (`ASSIGN TO WS-PATH` or `ASSIGN TO EXTERNAL DDNAME`).
    Name {
        /// Identifier or external DD symbol.
        sym: SymbolId,
        /// Explicit `DYNAMIC` or `EXTERNAL` modifier if specified.
        modifier: AssignModifier,
    },
    /// Standard device keyword (`DISPLAY`, `KEYBOARD`).
    Device(SymbolId),
}

/// Explicit binding modifier inside `ASSIGN TO [DISK | PRINTER | EXTERNAL | DYNAMIC] name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssignModifier {
    /// Governed by dialect `assign-clause` default.
    Unspecified,
    /// `ASSIGN TO DISK [name-or-lit]`.
    Disk,
    /// `ASSIGN TO PRINTER [name-or-lit]`.
    Printer,
    /// `ASSIGN TO DYNAMIC data-name`.
    Dynamic,
    /// `ASSIGN TO EXTERNAL env-name`.
    External,
}

/// File organization in `ORGANIZATION IS ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileOrganization {
    /// Record-sequential (`ORGANIZATION IS SEQUENTIAL`, default).
    Sequential,
    /// Newline-delimited text (`ORGANIZATION IS LINE SEQUENTIAL`).
    LineSequential,
    /// Slot-numbered relative records (`ORGANIZATION IS RELATIVE`).
    Relative,
    /// B+Tree keyed ISAM records (`ORGANIZATION IS INDEXED`).
    Indexed,
}

/// File access mode in `ACCESS MODE IS ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessMode {
    /// Sequential traversal (`ACCESS MODE IS SEQUENTIAL`, default).
    Sequential,
    /// Direct key/slot lookup (`ACCESS MODE IS RANDOM`).
    Random,
    /// Mixed sequential and random access (`ACCESS MODE IS DYNAMIC`).
    Dynamic,
}

/// Duplicate key policy on `ALTERNATE RECORD KEY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicatePolicy {
    /// Keys must be unique.
    Unique,
    /// `WITH DUPLICATES` permitted (FIFO order).
    WithDuplicates,
}

/// Primary `RECORD KEY IS ...` specification (supporting split keys `name = seg1 seg2` / `name SOURCE IS seg1, seg2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordKeySpec {
    /// Optional synthetic split-key alias symbol (`Some(name)` when `=` or `SOURCE IS` was used).
    pub split_name: Option<SymbolId>,
    /// Key data-item segments (1 for standard key, >1 for split key).
    pub segments: Vec<Vec<SymbolId>>,
    /// Source span of the `RECORD KEY` clause.
    pub span: SourceSpan,
}

/// Sparse-index suppression clause on `ALTERNATE RECORD KEY` (`SUPPRESS WHEN [ALL] lit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AltKeySuppression {
    /// Suppress index entry when every byte equals the repeated literal/figurative (`SUPPRESS WHEN ALL lit`).
    WhenAll(SymbolId),
    /// Suppress index entry when key equals the exact literal/figurative (`SUPPRESS WHEN lit`).
    WhenLiteral(SymbolId),
}

/// Secondary `ALTERNATE RECORD KEY IS ... [WITH DUPLICATES] [SUPPRESS WHEN ...]` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlternateKeySpec {
    /// Optional synthetic split-key alias symbol (`Some(name)` when `=` or `SOURCE IS` was used).
    pub split_name: Option<SymbolId>,
    /// Key data-item segments.
    pub segments: Vec<Vec<SymbolId>>,
    /// Duplicate key policy.
    pub duplicates: DuplicatePolicy,
    /// Optional sparse-index suppression rule.
    pub suppression: Option<AltKeySuppression>,
    /// Source span.
    pub span: SourceSpan,
}

/// File `SHARING WITH ...` concurrency specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharingModeSpec {
    /// Concurrent read/write sharing permitted (`SHARING WITH ALL OTHER`).
    AllOther,
    /// Exclusive access (`SHARING WITH NO OTHER`).
    NoOther,
    /// Concurrent readers permitted, writers blocked (`SHARING WITH READ ONLY`).
    ReadOnly,
}

/// File `LOCK MODE IS ...` specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockModeSpec {
    /// Manual record/file locking (`LOCK MODE IS MANUAL`).
    Manual,
    /// Automatic record locking (`LOCK MODE IS AUTOMATIC`).
    Automatic,
    /// Exclusive file lock (`LOCK MODE IS EXCLUSIVE`).
    Exclusive,
}

/// Record-lock multiplicity specified on `LOCK MODE ... WITH LOCK ON [MULTIPLE] RECORD[S]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LockRecordCardinality {
    /// Default single-record lock (`WITH LOCK ON RECORD`; new lock releases prior lock).
    #[default]
    SingleRecord,
    /// Multi-record lock (`WITH LOCK ON MULTIPLE RECORDS`; locks accumulate until `UNLOCK`/`CLOSE`).
    MultipleRecords,
}

/// Syntax-form classification of an `ASSIGN` target clause for `-fassign-*` diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssignClauseFlavor {
    /// Standard `ASSIGN [TO] [DISK | PRINTER] target`.
    Standard,
    /// `ASSIGN [TO] {USING | VARYING} var` or `ASSIGN DISK USING var` (`assign-using-variable`).
    UsingOrVarying,
    /// `ASSIGN DISK FROM var` (`assign-disk-from`).
    DiskFrom,
    /// Explicit `ASSIGN [TO] {DYNAMIC | EXTERNAL} ...` (`assign-ext-dyn`).
    ExplicitDynamicOrExternal,
}

/// Source-level metadata parallel to [`FileControlEntry::assign_targets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssignTargetMeta {
    /// Clause syntax flavor (`USING`/`VARYING`, `DISK FROM`, `DYNAMIC`/`EXTERNAL`, or standard).
    pub flavor: AssignClauseFlavor,
    /// Diagnostic span matching `cobc` reduction position.
    pub diag_span: SourceSpan,
}

/// Extended `SELECT` clause spans and vendor syntax metadata preserved for semantic diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectSyntaxMeta {
    /// Per-target metadata parallel to `FileControlEntry::assign_targets`.
    pub assign_meta: Vec<AssignTargetMeta>,
    /// Span of the `ORGANIZATION` keyword or organization mode token, if explicitly written.
    pub organization_span: Option<SourceSpan>,
    /// Span of the secondary VSAM status item, if present.
    pub secondary_status_span: Option<SourceSpan>,
    /// Span of the file-level `COLLATING SEQUENCE` clause, if present.
    pub collating_span: Option<SourceSpan>,
    /// Per-key `COLLATING SEQUENCE OF <key> IS <alphabet>` clauses `(key_sym, alphabet_sym, span)`.
    pub key_collating_clauses: Vec<(SymbolId, SymbolId, SourceSpan)>,
    /// Spans of `COLLATING SEQUENCE ... FOR NATIONAL ...` clauses.
    pub national_collating_spans: Vec<SourceSpan>,
    /// Parsed `RECORD DELIMITER IS <mode>` clauses `(mode_sym, span, preceded_explicit_org)`.
    pub record_delimiters: Vec<(SymbolId, SourceSpan, bool)>,
    /// Per-segment spans for `record_key`.
    pub record_key_seg_spans: Vec<SourceSpan>,
    /// Per-key per-segment spans parallel to `alternate_keys`.
    pub alt_key_seg_spans: Vec<Vec<SourceSpan>>,
    /// `PASSWORD IS <sym>` clauses recorded on primary or alternate keys `(sym, span)`.
    pub password_clauses: Vec<(SymbolId, SourceSpan)>,
    /// Unimplemented `SELECT` sub-clauses `(clause_label, span)` such as `"WITH MASS-UPDATE"`.
    pub unimplemented_clauses: Vec<(&'static str, SourceSpan)>,
    /// Obsolete OS/VS `SELECT` sub-clauses `(clause_label, span)` such as `"FILE-LIMIT"`.
    pub obsolete_clauses: Vec<(&'static str, SourceSpan)>,
    /// Optional CODASYL `COBOL-65`/`COBOL-68` `ACTUAL KEY IS <qualified-name>` path and clause span.
    pub actual_key: Option<(Vec<SymbolId>, SourceSpan)>,
    /// Optional span of the `[FILE] STATUS IS` clause for standard era gating.
    pub file_status_span: Option<SourceSpan>,
    /// Whether `WITH LOCK ON MULTIPLE RECORDS` was declared on `LOCK MODE`.
    pub lock_cardinality: LockRecordCardinality,
}

/// Single `SELECT [OPTIONAL] file-name ASSIGN TO ...` entry in `FILE-CONTROL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileControlEntry {
    /// Internal COBOL file connector symbol.
    pub file_name: SymbolId,
    /// `SELECT OPTIONAL` flag.
    pub optionality: SelectOptionality,
    /// `ASSIGN TO` target list.
    pub assign_targets: Vec<AssignTarget>,
    /// File organization (defaults to `Sequential`).
    pub organization: FileOrganization,
    /// File access mode (defaults to `Sequential`).
    pub access_mode: AccessMode,
    /// Primary `RECORD KEY` (required for `Indexed`).
    pub record_key: Option<RecordKeySpec>,
    /// Secondary `ALTERNATE RECORD KEY` list.
    pub alternate_keys: Vec<AlternateKeySpec>,
    /// Qualified `RELATIVE KEY` path (for `Relative` random/dynamic access).
    pub relative_key: Option<Vec<SymbolId>>,
    /// Primary `FILE STATUS IS ...` qualified path.
    pub file_status: Option<Vec<SymbolId>>,
    /// Optional secondary VSAM/extended status target.
    pub secondary_status: Option<Vec<SymbolId>>,
    /// Optional `LOCK MODE` setting.
    pub lock_mode: Option<LockModeSpec>,
    /// Batched `LOCK MODE ... WITH MASS-UPDATE` / `WITH BULK-ADDITION` hint.
    pub lock_batch_hint: FileLockBatchHint,
    /// Optional `SHARING WITH` setting.
    pub sharing_mode: Option<SharingModeSpec>,
    /// Optional `PADDING CHARACTER` symbol.
    pub padding_char: Option<SymbolId>,
    /// Optional `COLLATING SEQUENCE` alphabet symbol.
    pub collating_sequence: Option<SymbolId>,
    /// Count of duplicate `ORGANIZATION` clauses seen (for semantic diagnostics).
    pub organization_clause_count: u8,
    /// Extended spans and vendor syntax metadata for diagnostics.
    pub syntax_meta: SelectSyntaxMeta,
    /// Source span of the `SELECT` entry.
    pub span: SourceSpan,
}

/// Kind of `SAME [RECORD | SORT | SORT-MERGE] AREA` sharing clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SameAreaKind {
    /// `SAME AREA FOR ...` buffer sharing.
    BufferArea,
    /// `SAME RECORD AREA FOR ...` record storage sharing.
    RecordArea,
    /// `SAME SORT AREA` or `SAME SORT-MERGE AREA`.
    SortMergeArea,
}

/// `SAME ... AREA FOR file-1 file-2 ...` clause inside `I-O-CONTROL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameAreaClause {
    /// Area sharing kind.
    pub kind: SameAreaKind,
    /// Participating file names.
    pub files: Vec<SymbolId>,
    /// Source span.
    pub span: SourceSpan,
}

/// `I-O-CONTROL.` paragraph AST node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IoControlParagraph {
    /// `SAME ... AREA` clauses.
    pub same_areas: Vec<SameAreaClause>,
    /// `APPLY COMMIT [ON] target...` target symbols and spans.
    pub apply_commit_targets: Vec<(SymbolId, SourceSpan)>,
    /// Obsolete `I-O-CONTROL` phrases `(phrase_label, span)` such as `"MULTIPLE FILE TAPE"`.
    pub obsolete_clauses: Vec<(&'static str, SourceSpan)>,
}

/// `INPUT-OUTPUT SECTION.` AST node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputOutputSection {
    /// `FILE-CONTROL` entries.
    pub file_control: Vec<FileControlEntry>,
    /// `I-O-CONTROL` declarations.
    pub io_control: IoControlParagraph,
}

/// Complete `ENVIRONMENT DIVISION` AST node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvironmentDivision {
    /// `CONFIGURATION SECTION` declarations.
    pub configuration: ConfigurationSection,
    /// `INPUT-OUTPUT SECTION` declarations.
    pub input_output: InputOutputSection,
    /// Source span if explicitly present.
    pub span: Option<SourceSpan>,
}
