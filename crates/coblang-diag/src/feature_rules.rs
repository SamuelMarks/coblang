//! Strongly-typed `.conf` / `-f` feature-rule keys and dedicated `DialectConfig` policy types.

use core::fmt;

/// Vendor file-organization format override (`file-format:` / `-fmf-files`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileFormatProfile {
    /// Standard / native `coblang` ISAM and sequential file layout (`file-format: default`).
    #[default]
    DefaultDialect,
    /// Micro Focus compatible file header/record layout (`file-format: mf`).
    MicroFocus,
    /// `GnuCOBOL` ISAM compatible file layout (`file-format: gc`).
    GcIsam,
}

/// Compile-time / runtime recursive active-program check policy (`recursive-check:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RecursiveCheckPolicy {
    /// Enforce non-recursive active-program re-entry diagnostics (`recursive-check: yes`).
    #[default]
    Enforced,
    /// Allow re-entering non-`RECURSIVE` programs (`recursive-check: no` / `-fno-recursive-check`).
    Disabled,
}

/// Working-Storage / pointer memory-bounds canary instrumentation mode (`-fmemory-check`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MemoryCheckPolicy {
    /// Memory guard canaries disabled (`-fno-memory-check` / `-fmemory-check=none`).
    #[default]
    Disabled,
    /// Guard all eligible Working-Storage root items (`-fmemory-check` / `-fmemory-check=all`).
    AllStorage,
    /// Guard pointer-targeted storage items only (`-fmemory-check=pointer`).
    PointerOnly,
}

/// Individual COBOL Data Division storage scope selectable by `-fdump=<scope>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DumpDivisionScope {
    /// `FILE SECTION` (`fd`).
    File,
    /// `WORKING-STORAGE SECTION` (`ws`).
    WorkingStorage,
    /// `LOCAL-STORAGE SECTION` (`lo`).
    LocalStorage,
    /// `LINKAGE SECTION` (`ls`).
    Linkage,
    /// `SCREEN SECTION` (`sc`).
    Screen,
}

impl DumpDivisionScope {
    /// Parses a lowercase `-fdump=` scope token (`"fd"`, `"ws"`, `"lo"`, `"ls"`, or `"sc"`).
    ///
    /// # Arguments
    ///
    /// * `tok` - Trimmed lowercase scope abbreviation.
    #[must_use]
    pub fn from_token(tok: &str) -> Option<Self> {
        match tok {
            "fd" => Some(Self::File),
            "ws" => Some(Self::WorkingStorage),
            "lo" => Some(Self::LocalStorage),
            "ls" => Some(Self::Linkage),
            "sc" => Some(Self::Screen),
            _ => None,
        }
    }

    /// Returns the single-bit mask corresponding to this storage scope.
    #[must_use]
    pub const fn bit(self) -> u8 {
        match self {
            Self::File => 1 << 0,
            Self::WorkingStorage => 1 << 1,
            Self::LocalStorage => 1 << 2,
            Self::Linkage => 1 << 3,
            Self::Screen => 1 << 4,
        }
    }
}

/// Bitmask of Data Division sections instrumented for `-fdump` abort dumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DumpDivisionsMask {
    /// Bitwise OR of enabled [`DumpDivisionScope::bit`] values (`0` = disabled).
    bits: u8,
}

impl DumpDivisionsMask {
    /// Empty mask with `-fdump` disabled.
    pub const NONE: Self = Self { bits: 0 };
    /// Full mask enabling all five storage scopes (`fd`, `ws`, `lo`, `ls`, `sc`).
    pub const ALL: Self = Self { bits: 0x1F };

    /// Returns `true` if at least one storage scope is enabled for abort dumping.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.bits != 0
    }

    /// Returns `true` if `scope` is enabled in this mask.
    ///
    /// # Arguments
    ///
    /// * `scope` - Storage section scope to query.
    #[must_use]
    pub const fn contains(self, scope: DumpDivisionScope) -> bool {
        (self.bits & scope.bit()) != 0
    }

    /// Enables all five storage scopes (`-fdump` / `-fdump=all`).
    pub const fn enable_all(&mut self) {
        self.bits = Self::ALL.bits;
    }

    /// Clears all storage scopes (`-fno-dump` / `-fdump=none`).
    pub const fn clear_all(&mut self) {
        self.bits = 0;
    }

    /// Enables a single `scope` in this mask.
    ///
    /// # Arguments
    ///
    /// * `scope` - Storage section scope to enable.
    pub const fn enable_scope(&mut self, scope: DumpDivisionScope) {
        self.bits |= scope.bit();
    }

    /// Disables a single `scope` in this mask.
    ///
    /// # Arguments
    ///
    /// * `scope` - Storage section scope to disable.
    pub const fn disable_scope(&mut self, scope: DumpDivisionScope) {
        self.bits &= !scope.bit();
    }
}

/// Unreachable branch elimination / diagnostic suppression policy (`-fremove-unreachable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DeadCodePolicy {
    /// Prune compile-time dead branches and suppress dead-branch runtime warnings (`-fremove-unreachable`).
    #[default]
    RemoveUnreachable,
    /// Retain dead branches (`-fno-remove-unreachable`).
    RetainUnreachable,
}

/// Algebraic numeric fast-comparison lowering policy (`-ffast-compare`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FastComparePolicy {
    /// Enable direct integer/BCD fast-path comparisons (`-ffast-compare`).
    #[default]
    Enabled,
    /// Force full runtime decimal normalization on comparisons (`-fno-fast-compare`).
    Disabled,
}

/// Driver-level invocation flags propagated alongside [`crate::DialectConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverDialectFlag {
    /// Invoked under `gcobol` driver flavor.
    GcobolFlavor,
    /// Invoked under `cobc` (`GnuCOBOL`) compatibility driver flavor.
    CobcFlavor,
    /// Compiling an executable main entrypoint (`-x`).
    ExecutableMain,
    /// Custom `-fcallfh=<handler>` external file handler is attached.
    HasCallfh,
    /// `-fdiagnostics-show-option` suffix formatting requested.
    DiagShowOption,
    /// `-Wno-dialect` / `-w` dialect-warning suppression active.
    SuppressDialectWarnings,
    /// Explicit `-Wunsupported` / `-Werror=unsupported` active.
    ExplicitWarnUnsupported,
}

impl DriverDialectFlag {
    /// Returns the bitmask slot for this driver flag.
    #[must_use]
    const fn bit(self) -> u8 {
        match self {
            Self::GcobolFlavor => 1 << 0,
            Self::ExecutableMain => 1 << 1,
            Self::HasCallfh => 1 << 2,
            Self::DiagShowOption => 1 << 3,
            Self::SuppressDialectWarnings => 1 << 4,
            Self::ExplicitWarnUnsupported => 1 << 5,
            Self::CobcFlavor => 1 << 6,
        }
    }
}

/// Compact bitmask of active [`DriverDialectFlag`] switches on [`crate::DialectConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DriverDialectFlags {
    /// Bitwise OR of active [`DriverDialectFlag`] bits.
    bits: u8,
}

impl DriverDialectFlags {
    /// Returns `true` when `flag` is set.
    ///
    /// # Arguments
    ///
    /// * `flag` - Driver flag to query.
    #[must_use]
    pub const fn contains(self, flag: DriverDialectFlag) -> bool {
        (self.bits & flag.bit()) != 0
    }

    /// Sets or clears `flag` in this bitmask.
    ///
    /// # Arguments
    ///
    /// * `flag` - Driver flag to mutate.
    /// * `enabled` - `true` to set `flag`, `false` to clear `flag`.
    pub const fn set(&mut self, flag: DriverDialectFlag, enabled: bool) {
        if enabled {
            self.bits |= flag.bit();
        } else {
            self.bits &= !flag.bit();
        }
    }
}

/// Strongly-typed `.conf` and `-f` feature-disposition rule key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FeatureRuleKey {
    /// `.conf` feature rule `accept-auto`.
    AcceptAuto,
    /// `.conf` feature rule `accept-display-extensions`.
    AcceptDisplayExtensions,
    /// `.conf` feature rule `accept-update`.
    AcceptUpdate,
    /// `.conf` feature rule `acu-literals`.
    AcuLiterals,
    /// `.conf` feature rule `acucobol-literals`.
    AcucobolLiterals,
    /// `.conf` feature rule `acucomment`.
    Acucomment,
    /// `.conf` feature rule `align-opt`.
    AlignOpt,
    /// `.conf` feature rule `align-record`.
    AlignRecord,
    /// `.conf` feature rule `allocate-statement`.
    AllocateStatement,
    /// `.conf` feature rule `alter-statement`.
    AlterStatement,
    /// `.conf` feature rule `arithmetic-osvs`.
    ArithmeticOsvs,
    /// `.conf` feature rule `assign-disk-from`.
    AssignDiskFrom,
    /// `.conf` feature rule `assign-ext-dyn`.
    AssignExtDyn,
    /// `.conf` feature rule `assign-using-variable`.
    AssignUsingVariable,
    /// `.conf` feature rule `assign-variable`.
    AssignVariable,
    /// `.conf` feature rule `author-paragraph`.
    AuthorParagraph,
    /// `.conf` feature rule `binary-comp-1`.
    BinaryComp1,
    /// `.conf` feature rule `binary-literals`.
    BinaryLiterals,
    /// `.conf` feature rule `binary-sync-clause`.
    BinarySyncClause,
    /// `.conf` feature rule `call-convention-linkage`.
    CallConventionLinkage,
    /// `.conf` feature rule `call-convention-mnemonic`.
    CallConventionMnemonic,
    /// `.conf` feature rule `call-overflow`.
    CallOverflow,
    /// `.conf` feature rule `call-statement`.
    CallStatement,
    /// `.conf` feature rule `comment-paragraphs`.
    CommentParagraphs,
    /// `.conf` feature rule `communication-section`.
    CommunicationSection,
    /// CLI `-f` feature rule `comp-6`.
    Comp6,
    /// `.conf` feature rule `console-is-crt`.
    ConsoleIsCrt,
    /// `.conf` feature rule `constant-01`.
    Constant01,
    /// `.conf` feature rule `constant-78`.
    Constant78,
    /// `.conf` feature rule `constant-section`.
    ConstantSection,
    /// `.conf` feature rule `continue-after`.
    ContinueAfter,
    /// `.conf` feature rule `control-division`.
    ControlDivision,
    /// `.conf` feature rule `copy-statement`.
    CopyStatement,
    /// `.conf` feature rule `data-records-clause`.
    DataRecordsClause,
    /// `.conf` feature rule `debugging-line`.
    DebuggingLine,
    /// `.conf` feature rule `debugging-mode`.
    DebuggingMode,
    /// `.conf` feature rule `define-constant-directive`.
    DefineConstantDirective,
    /// `.conf` feature rule `depending-on-not-fixed`.
    DependingOnNotFixed,
    /// `.conf` feature rule `device-mnemonics`.
    DeviceMnemonics,
    /// `.conf` feature rule `display-special-fig-consts`.
    DisplaySpecialFigConsts,
    /// `.conf` feature rule `ebcdic-symbolic-characters`.
    EbcdicSymbolicCharacters,
    /// CLI `-f` feature rule `ec-data-incompatible`.
    EcDataIncompatible,
    /// `.conf` feature rule `ec-exception`.
    EcException,
    /// CLI `-f` feature rule `ec-size-exponentiation`.
    EcSizeExponentiation,
    /// CLI `-f` feature rule `ec-size-overflow`.
    EcSizeOverflow,
    /// CLI `-f` feature rule `ec-size-truncation`.
    EcSizeTruncation,
    /// CLI `-f` feature rule `ec-size-zero-divide`.
    EcSizeZeroDivide,
    /// `.conf` feature rule `eject-statement`.
    EjectStatement,
    /// CLI `-f` feature rule `entry-for-goto`.
    EntryForGoto,
    /// `.conf` feature rule `entry-statement`.
    EntryStatement,
    /// `.conf` feature rule `evaluate-statement`.
    EvaluateStatement,
    /// `.conf` feature rule `examine-statement`.
    ExamineStatement,
    /// `.conf` feature rule `filename-mapping`.
    FilenameMapping,
    /// `.conf` feature rule `float-decimal-usage`.
    FloatDecimalUsage,
    /// `.conf` feature rule `free-format`.
    FreeFormat,
    /// `.conf` feature rule `free-redefines-position`.
    FreeRedefinesPosition,
    /// `.conf` feature rule `function-id`.
    FunctionId,
    /// `.conf` feature rule `goto-entry`.
    GotoEntry,
    /// `.conf` feature rule `goto-statement-without-name`.
    GotoStatementWithoutName,
    /// `.conf` feature rule `hexadecimal-boolean`.
    HexadecimalBoolean,
    /// `.conf` feature rule `hexadecimal-boolean-literals`.
    HexadecimalBooleanLiterals,
    /// `.conf` feature rule `hexadecimal-h-literals`.
    HexadecimalHLiterals,
    /// `.conf` feature rule `hexadecimal-national-literals`.
    HexadecimalNationalLiterals,
    /// `.conf` feature rule `hexadecimal-utf8-literals`.
    HexadecimalUtf8Literals,
    /// `.conf` feature rule `hostsign`.
    Hostsign,
    /// `.conf` feature rule `hp-octal-literals`.
    HpOctalLiterals,
    /// CLI `-f` feature rule `ibm-sync`.
    IbmSync,
    /// CLI `-f` feature rule `ibmcomp`.
    Ibmcomp,
    /// `.conf` feature rule `implicit-assign-dynamic-var`.
    ImplicitAssignDynamicVar,
    /// CLI `-f` feature rule `implicit-goback-check`.
    ImplicitGobackCheck,
    /// `.conf` feature rule `incorrect-conf-sec-order`.
    IncorrectConfSecOrder,
    /// `.conf` feature rule `indexed-by-clause`.
    IndexedByClause,
    /// `.conf` feature rule `indexed-organization`.
    IndexedOrganization,
    /// `.conf` feature rule `init-justify`.
    InitJustify,
    /// `.conf` feature rule `initialize-statement`.
    InitializeStatement,
    /// `.conf` feature rule `inspect-statement`.
    InspectStatement,
    /// `.conf` feature rule `json-statement`.
    JsonStatement,
    /// `.conf` feature rule `keycompress`.
    Keycompress,
    /// `.conf` feature rule `label-records-clause`.
    LabelRecordsClause,
    /// `.conf` feature rule `length-in-data-division`.
    LengthInDataDivision,
    /// `.conf` feature rule `line-col-zero-default`.
    LineColZeroDefault,
    /// `.conf` feature rule `listing-statements`.
    ListingStatements,
    /// `.conf` feature rule `local-implies-recursive`.
    LocalImpliesRecursive,
    /// `.conf` feature rule `memory-size-clause`.
    MemorySizeClause,
    /// `.conf` feature rule `merge-statement`.
    MergeStatement,
    /// `.conf` feature rule `mfcomment`.
    Mfcomment,
    /// `.conf` feature rule `missing-period`.
    MissingPeriod,
    /// `.conf` feature rule `missing-statement`.
    MissingStatement,
    /// `.conf` feature rule `move-figurative-constant-to-numeric`.
    MoveFigurativeConstantToNumeric,
    /// `.conf` feature rule `move-figurative-quote-to-numeric`.
    MoveFigurativeQuoteToNumeric,
    /// `.conf` feature rule `move-figurative-space-to-numeric`.
    MoveFigurativeSpaceToNumeric,
    /// `.conf` feature rule `move-ibm`.
    MoveIbm,
    /// `.conf` feature rule `move-non-numeric-lit-to-numeric-is-zero`.
    MoveNonNumericLitToNumericIsZero,
    /// `.conf` feature rule `move-noninteger-to-alphanumeric`.
    MoveNonintegerToAlphanumeric,
    /// `.conf` feature rule `multiple-file-tape-clause`.
    MultipleFileTapeClause,
    /// `.conf` feature rule `national-character-literals`.
    NationalCharacterLiterals,
    /// `.conf` feature rule `national-literals`.
    NationalLiterals,
    /// `.conf` feature rule `national-usage`.
    NationalUsage,
    /// `.conf` feature rule `next-sentence-phrase`.
    NextSentencePhrase,
    /// `.conf` feature rule `no-echo-means-secure`.
    NoEchoMeansSecure,
    /// `.conf` feature rule `nonnumeric-with-numeric-group-usage`.
    NonnumericWithNumericGroupUsage,
    /// `.conf` feature rule `not-exception-before-exception`.
    NotExceptionBeforeException,
    /// `.conf` feature rule `note-statement`.
    NoteStatement,
    /// `.conf` feature rule `null-terminated-literals`.
    NullTerminatedLiterals,
    /// `.conf` feature rule `numeric-boolean`.
    NumericBoolean,
    /// `.conf` feature rule `numeric-pointer`.
    NumericPointer,
    /// `.conf` feature rule `numeric-value-for-edited-item`.
    NumericValueForEditedItem,
    /// `.conf` feature rule `occurs-max-length-without-subscript`.
    OccursMaxLengthWithoutSubscript,
    /// `.conf` feature rule `odo-last-varlen`.
    OdoLastVarlen,
    /// `.conf` feature rule `odo-without-to`.
    OdoWithoutTo,
    /// `.conf` feature rule `oo-cobol`.
    OoCobol,
    /// `.conf` feature rule `padding-character-clause`.
    PaddingCharacterClause,
    /// `.conf` feature rule `perform-varying-without-by`.
    PerformVaryingWithoutBy,
    /// `.conf` feature rule `picture-l`.
    PictureL,
    /// CLI `-f` feature rule `prof`.
    Prof,
    /// `.conf` feature rule `program-name-redefinition`.
    ProgramNameRedefinition,
    /// `.conf` feature rule `program-prototypes`.
    ProgramPrototypes,
    /// `.conf` feature rule `record-contains-depending-clause`.
    RecordContainsDependingClause,
    /// `.conf` feature rule `record-delim-with-fixed-recs`.
    RecordDelimWithFixedRecs,
    /// `.conf` feature rule `record-delimiter`.
    RecordDelimiter,
    /// `.conf` feature rule `record-sequential-advancing`.
    RecordSequentialAdvancing,
    /// `.conf` feature rule `records-mismatch-record-clause`.
    RecordsMismatchRecordClause,
    /// `.conf` feature rule `redefines-with-value`.
    RedefinesWithValue,
    /// CLI `-f` feature rule `ref-mod-group-bounds`.
    RefModGroupBounds,
    /// `.conf` feature rule `reference-bounds-check`.
    ReferenceBoundsCheck,
    /// `.conf` feature rule `reference-modification`.
    ReferenceModification,
    /// `.conf` feature rule `reference-out-of-declaratives`.
    ReferenceOutOfDeclaratives,
    /// `.conf` feature rule `relax-level-hierarchy`.
    RelaxLevelHierarchy,
    /// `.conf` feature rule `renames-clause`.
    RenamesClause,
    /// `.conf` feature rule `renames-uncommon-levels`.
    RenamesUncommonLevels,
    /// `.conf` feature rule `replace-statement`.
    ReplaceStatement,
    /// `.conf` feature rule `report-column-plus`.
    ReportColumnPlus,
    /// `.conf` feature rule `report-writer`.
    ReportWriter,
    /// `.conf` feature rule `same-as-clause`.
    SameAsClause,
    /// `.conf` feature rule `scope-terminators`.
    ScopeTerminators,
    /// `.conf` feature rule `search-statement`.
    SearchStatement,
    /// CLI `-f` feature rule `section-exit-check`.
    SectionExitCheck,
    /// `.conf` feature rule `section-segments`.
    SectionSegments,
    /// `.conf` feature rule `self-call-recursive`.
    SelfCallRecursive,
    /// `.conf` feature rule `sequential-delimiters`.
    SequentialDelimiters,
    /// CLI `-f` feature rule `set-notrace`.
    SetNotrace,
    /// CLI `-f` feature rule `set-trace`.
    SetTrace,
    /// `.conf` feature rule `sort-statement`.
    SortStatement,
    /// CLI `-f` feature rule `source-location`.
    SourceLocation,
    /// `.conf` feature rule `special-names-clause`.
    SpecialNamesClause,
    /// CLI `-f` feature rule `stack-check`.
    StackCheck,
    /// `.conf` feature rule `stop-error-statement`.
    StopErrorStatement,
    /// `.conf` feature rule `stop-identifier`.
    StopIdentifier,
    /// `.conf` feature rule `stop-identifier-statement`.
    StopIdentifierStatement,
    /// `.conf` feature rule `stop-literal`.
    StopLiteral,
    /// `.conf` feature rule `stop-literal-statement`.
    StopLiteralStatement,
    /// `.conf` feature rule `string-statement`.
    StringStatement,
    /// `.conf` feature rule `symbolic-constant`.
    SymbolicConstant,
    /// `.conf` feature rule `sync-left-right`.
    SyncLeftRight,
    /// `.conf` feature rule `synchronized-clause`.
    SynchronizedClause,
    /// `.conf` feature rule `title-statement`.
    TitleStatement,
    /// `.conf` feature rule `top-level-occurs-clause`.
    TopLevelOccursClause,
    /// CLI `-f` feature rule `trace`.
    Trace,
    /// CLI `-f` feature rule `traceall`.
    Traceall,
    /// `.conf` feature rule `transaction-statement`.
    TransactionStatement,
    /// `.conf` feature rule `type-to-clause`.
    TypeToClause,
    /// `.conf` feature rule `unstring-statement`.
    UnstringStatement,
    /// `.conf` feature rule `usage-type`.
    UsageType,
    /// `.conf` feature rule `use-for-debugging`.
    UseForDebugging,
    /// `.conf` feature rule `utf8-literals`.
    Utf8Literals,
    /// `.conf` feature rule `utf8-usage`.
    Utf8Usage,
    /// `.conf` feature rule `validate-statement`.
    ValidateStatement,
    /// `.conf` feature rule `value-of-clause`.
    ValueOfClause,
    /// `.conf` feature rule `vsam-status`.
    VsamStatus,
    /// `.conf` feature rule `word-continuation`.
    WordContinuation,
    /// `.conf` feature rule `xml-generate-extra-phrases`.
    XmlGenerateExtraPhrases,
    /// `.conf` feature rule `zero-length-literals`.
    ZeroLengthLiterals,
}

/// Canonical sorted `(FeatureRuleKey, tag_str, is_conf_key)` lookup table for binary search.
const FEATURE_RULE_TABLE: &[(FeatureRuleKey, &str, bool)] = &[
    (FeatureRuleKey::AcceptAuto, "accept-auto", true),
    (
        FeatureRuleKey::AcceptDisplayExtensions,
        "accept-display-extensions",
        true,
    ),
    (FeatureRuleKey::AcceptUpdate, "accept-update", true),
    (FeatureRuleKey::AcuLiterals, "acu-literals", true),
    (FeatureRuleKey::AcucobolLiterals, "acucobol-literals", true),
    (FeatureRuleKey::Acucomment, "acucomment", true),
    (FeatureRuleKey::AlignOpt, "align-opt", true),
    (FeatureRuleKey::AlignRecord, "align-record", true),
    (
        FeatureRuleKey::AllocateStatement,
        "allocate-statement",
        true,
    ),
    (FeatureRuleKey::AlterStatement, "alter-statement", true),
    (FeatureRuleKey::ArithmeticOsvs, "arithmetic-osvs", true),
    (FeatureRuleKey::AssignDiskFrom, "assign-disk-from", true),
    (FeatureRuleKey::AssignExtDyn, "assign-ext-dyn", true),
    (
        FeatureRuleKey::AssignUsingVariable,
        "assign-using-variable",
        true,
    ),
    (FeatureRuleKey::AssignVariable, "assign-variable", true),
    (FeatureRuleKey::AuthorParagraph, "author-paragraph", true),
    (FeatureRuleKey::BinaryComp1, "binary-comp-1", true),
    (FeatureRuleKey::BinaryLiterals, "binary-literals", true),
    (FeatureRuleKey::BinarySyncClause, "binary-sync-clause", true),
    (
        FeatureRuleKey::CallConventionLinkage,
        "call-convention-linkage",
        true,
    ),
    (
        FeatureRuleKey::CallConventionMnemonic,
        "call-convention-mnemonic",
        true,
    ),
    (FeatureRuleKey::CallOverflow, "call-overflow", true),
    (FeatureRuleKey::CallStatement, "call-statement", true),
    (
        FeatureRuleKey::CommentParagraphs,
        "comment-paragraphs",
        true,
    ),
    (
        FeatureRuleKey::CommunicationSection,
        "communication-section",
        true,
    ),
    (FeatureRuleKey::Comp6, "comp-6", false),
    (FeatureRuleKey::ConsoleIsCrt, "console-is-crt", true),
    (FeatureRuleKey::Constant01, "constant-01", true),
    (FeatureRuleKey::Constant78, "constant-78", true),
    (FeatureRuleKey::ConstantSection, "constant-section", true),
    (FeatureRuleKey::ContinueAfter, "continue-after", true),
    (FeatureRuleKey::ControlDivision, "control-division", true),
    (FeatureRuleKey::CopyStatement, "copy-statement", true),
    (
        FeatureRuleKey::DataRecordsClause,
        "data-records-clause",
        true,
    ),
    (FeatureRuleKey::DebuggingLine, "debugging-line", true),
    (FeatureRuleKey::DebuggingMode, "debugging-mode", true),
    (
        FeatureRuleKey::DefineConstantDirective,
        "define-constant-directive",
        true,
    ),
    (
        FeatureRuleKey::DependingOnNotFixed,
        "depending-on-not-fixed",
        true,
    ),
    (FeatureRuleKey::DeviceMnemonics, "device-mnemonics", true),
    (
        FeatureRuleKey::DisplaySpecialFigConsts,
        "display-special-fig-consts",
        true,
    ),
    (
        FeatureRuleKey::EbcdicSymbolicCharacters,
        "ebcdic-symbolic-characters",
        true,
    ),
    (
        FeatureRuleKey::EcDataIncompatible,
        "ec-data-incompatible",
        false,
    ),
    (FeatureRuleKey::EcException, "ec-exception", true),
    (
        FeatureRuleKey::EcSizeExponentiation,
        "ec-size-exponentiation",
        false,
    ),
    (FeatureRuleKey::EcSizeOverflow, "ec-size-overflow", false),
    (
        FeatureRuleKey::EcSizeTruncation,
        "ec-size-truncation",
        false,
    ),
    (
        FeatureRuleKey::EcSizeZeroDivide,
        "ec-size-zero-divide",
        false,
    ),
    (FeatureRuleKey::EjectStatement, "eject-statement", true),
    (FeatureRuleKey::EntryForGoto, "entry-for-goto", false),
    (FeatureRuleKey::EntryStatement, "entry-statement", true),
    (
        FeatureRuleKey::EvaluateStatement,
        "evaluate-statement",
        true,
    ),
    (FeatureRuleKey::ExamineStatement, "examine-statement", true),
    (FeatureRuleKey::FilenameMapping, "filename-mapping", true),
    (
        FeatureRuleKey::FloatDecimalUsage,
        "float-decimal-usage",
        true,
    ),
    (FeatureRuleKey::FreeFormat, "free-format", true),
    (
        FeatureRuleKey::FreeRedefinesPosition,
        "free-redefines-position",
        true,
    ),
    (FeatureRuleKey::FunctionId, "function-id", true),
    (FeatureRuleKey::GotoEntry, "goto-entry", true),
    (
        FeatureRuleKey::GotoStatementWithoutName,
        "goto-statement-without-name",
        true,
    ),
    (
        FeatureRuleKey::HexadecimalBoolean,
        "hexadecimal-boolean",
        true,
    ),
    (
        FeatureRuleKey::HexadecimalBooleanLiterals,
        "hexadecimal-boolean-literals",
        true,
    ),
    (
        FeatureRuleKey::HexadecimalHLiterals,
        "hexadecimal-h-literals",
        true,
    ),
    (
        FeatureRuleKey::HexadecimalNationalLiterals,
        "hexadecimal-national-literals",
        true,
    ),
    (
        FeatureRuleKey::HexadecimalUtf8Literals,
        "hexadecimal-utf8-literals",
        true,
    ),
    (FeatureRuleKey::Hostsign, "hostsign", true),
    (FeatureRuleKey::HpOctalLiterals, "hp-octal-literals", true),
    (FeatureRuleKey::IbmSync, "ibm-sync", false),
    (FeatureRuleKey::Ibmcomp, "ibmcomp", false),
    (
        FeatureRuleKey::ImplicitAssignDynamicVar,
        "implicit-assign-dynamic-var",
        true,
    ),
    (
        FeatureRuleKey::ImplicitGobackCheck,
        "implicit-goback-check",
        false,
    ),
    (
        FeatureRuleKey::IncorrectConfSecOrder,
        "incorrect-conf-sec-order",
        true,
    ),
    (FeatureRuleKey::IndexedByClause, "indexed-by-clause", true),
    (
        FeatureRuleKey::IndexedOrganization,
        "indexed-organization",
        true,
    ),
    (FeatureRuleKey::InitJustify, "init-justify", true),
    (
        FeatureRuleKey::InitializeStatement,
        "initialize-statement",
        true,
    ),
    (FeatureRuleKey::InspectStatement, "inspect-statement", true),
    (FeatureRuleKey::JsonStatement, "json-statement", true),
    (FeatureRuleKey::Keycompress, "keycompress", true),
    (
        FeatureRuleKey::LabelRecordsClause,
        "label-records-clause",
        true,
    ),
    (
        FeatureRuleKey::LengthInDataDivision,
        "length-in-data-division",
        true,
    ),
    (
        FeatureRuleKey::LineColZeroDefault,
        "line-col-zero-default",
        true,
    ),
    (
        FeatureRuleKey::ListingStatements,
        "listing-statements",
        true,
    ),
    (
        FeatureRuleKey::LocalImpliesRecursive,
        "local-implies-recursive",
        true,
    ),
    (FeatureRuleKey::MemorySizeClause, "memory-size-clause", true),
    (FeatureRuleKey::MergeStatement, "merge-statement", true),
    (FeatureRuleKey::Mfcomment, "mfcomment", true),
    (FeatureRuleKey::MissingPeriod, "missing-period", true),
    (FeatureRuleKey::MissingStatement, "missing-statement", true),
    (
        FeatureRuleKey::MoveFigurativeConstantToNumeric,
        "move-figurative-constant-to-numeric",
        true,
    ),
    (
        FeatureRuleKey::MoveFigurativeQuoteToNumeric,
        "move-figurative-quote-to-numeric",
        true,
    ),
    (
        FeatureRuleKey::MoveFigurativeSpaceToNumeric,
        "move-figurative-space-to-numeric",
        true,
    ),
    (FeatureRuleKey::MoveIbm, "move-ibm", true),
    (
        FeatureRuleKey::MoveNonNumericLitToNumericIsZero,
        "move-non-numeric-lit-to-numeric-is-zero",
        true,
    ),
    (
        FeatureRuleKey::MoveNonintegerToAlphanumeric,
        "move-noninteger-to-alphanumeric",
        true,
    ),
    (
        FeatureRuleKey::MultipleFileTapeClause,
        "multiple-file-tape-clause",
        true,
    ),
    (
        FeatureRuleKey::NationalCharacterLiterals,
        "national-character-literals",
        true,
    ),
    (FeatureRuleKey::NationalLiterals, "national-literals", true),
    (FeatureRuleKey::NationalUsage, "national-usage", true),
    (
        FeatureRuleKey::NextSentencePhrase,
        "next-sentence-phrase",
        true,
    ),
    (
        FeatureRuleKey::NoEchoMeansSecure,
        "no-echo-means-secure",
        true,
    ),
    (
        FeatureRuleKey::NonnumericWithNumericGroupUsage,
        "nonnumeric-with-numeric-group-usage",
        true,
    ),
    (
        FeatureRuleKey::NotExceptionBeforeException,
        "not-exception-before-exception",
        true,
    ),
    (FeatureRuleKey::NoteStatement, "note-statement", true),
    (
        FeatureRuleKey::NullTerminatedLiterals,
        "null-terminated-literals",
        true,
    ),
    (FeatureRuleKey::NumericBoolean, "numeric-boolean", true),
    (FeatureRuleKey::NumericPointer, "numeric-pointer", true),
    (
        FeatureRuleKey::NumericValueForEditedItem,
        "numeric-value-for-edited-item",
        true,
    ),
    (
        FeatureRuleKey::OccursMaxLengthWithoutSubscript,
        "occurs-max-length-without-subscript",
        true,
    ),
    (FeatureRuleKey::OdoLastVarlen, "odo-last-varlen", true),
    (FeatureRuleKey::OdoWithoutTo, "odo-without-to", true),
    (FeatureRuleKey::OoCobol, "oo-cobol", true),
    (
        FeatureRuleKey::PaddingCharacterClause,
        "padding-character-clause",
        true,
    ),
    (
        FeatureRuleKey::PerformVaryingWithoutBy,
        "perform-varying-without-by",
        true,
    ),
    (FeatureRuleKey::PictureL, "picture-l", true),
    (FeatureRuleKey::Prof, "prof", false),
    (
        FeatureRuleKey::ProgramNameRedefinition,
        "program-name-redefinition",
        true,
    ),
    (
        FeatureRuleKey::ProgramPrototypes,
        "program-prototypes",
        true,
    ),
    (
        FeatureRuleKey::RecordContainsDependingClause,
        "record-contains-depending-clause",
        true,
    ),
    (
        FeatureRuleKey::RecordDelimWithFixedRecs,
        "record-delim-with-fixed-recs",
        true,
    ),
    (FeatureRuleKey::RecordDelimiter, "record-delimiter", true),
    (
        FeatureRuleKey::RecordSequentialAdvancing,
        "record-sequential-advancing",
        true,
    ),
    (
        FeatureRuleKey::RecordsMismatchRecordClause,
        "records-mismatch-record-clause",
        true,
    ),
    (
        FeatureRuleKey::RedefinesWithValue,
        "redefines-with-value",
        true,
    ),
    (
        FeatureRuleKey::RefModGroupBounds,
        "ref-mod-group-bounds",
        false,
    ),
    (
        FeatureRuleKey::ReferenceBoundsCheck,
        "reference-bounds-check",
        true,
    ),
    (
        FeatureRuleKey::ReferenceModification,
        "reference-modification",
        true,
    ),
    (
        FeatureRuleKey::ReferenceOutOfDeclaratives,
        "reference-out-of-declaratives",
        true,
    ),
    (
        FeatureRuleKey::RelaxLevelHierarchy,
        "relax-level-hierarchy",
        true,
    ),
    (FeatureRuleKey::RenamesClause, "renames-clause", true),
    (
        FeatureRuleKey::RenamesUncommonLevels,
        "renames-uncommon-levels",
        true,
    ),
    (FeatureRuleKey::ReplaceStatement, "replace-statement", true),
    (FeatureRuleKey::ReportColumnPlus, "report-column-plus", true),
    (FeatureRuleKey::ReportWriter, "report-writer", true),
    (FeatureRuleKey::SameAsClause, "same-as-clause", true),
    (FeatureRuleKey::ScopeTerminators, "scope-terminators", true),
    (FeatureRuleKey::SearchStatement, "search-statement", true),
    (
        FeatureRuleKey::SectionExitCheck,
        "section-exit-check",
        false,
    ),
    (FeatureRuleKey::SectionSegments, "section-segments", true),
    (
        FeatureRuleKey::SelfCallRecursive,
        "self-call-recursive",
        true,
    ),
    (
        FeatureRuleKey::SequentialDelimiters,
        "sequential-delimiters",
        true,
    ),
    (FeatureRuleKey::SetNotrace, "set-notrace", false),
    (FeatureRuleKey::SetTrace, "set-trace", false),
    (FeatureRuleKey::SortStatement, "sort-statement", true),
    (FeatureRuleKey::SourceLocation, "source-location", false),
    (
        FeatureRuleKey::SpecialNamesClause,
        "special-names-clause",
        true,
    ),
    (FeatureRuleKey::StackCheck, "stack-check", false),
    (
        FeatureRuleKey::StopErrorStatement,
        "stop-error-statement",
        true,
    ),
    (FeatureRuleKey::StopIdentifier, "stop-identifier", true),
    (
        FeatureRuleKey::StopIdentifierStatement,
        "stop-identifier-statement",
        true,
    ),
    (FeatureRuleKey::StopLiteral, "stop-literal", true),
    (
        FeatureRuleKey::StopLiteralStatement,
        "stop-literal-statement",
        true,
    ),
    (FeatureRuleKey::StringStatement, "string-statement", true),
    (FeatureRuleKey::SymbolicConstant, "symbolic-constant", true),
    (FeatureRuleKey::SyncLeftRight, "sync-left-right", true),
    (
        FeatureRuleKey::SynchronizedClause,
        "synchronized-clause",
        true,
    ),
    (FeatureRuleKey::TitleStatement, "title-statement", true),
    (
        FeatureRuleKey::TopLevelOccursClause,
        "top-level-occurs-clause",
        true,
    ),
    (FeatureRuleKey::Trace, "trace", false),
    (FeatureRuleKey::Traceall, "traceall", false),
    (
        FeatureRuleKey::TransactionStatement,
        "transaction-statement",
        true,
    ),
    (FeatureRuleKey::TypeToClause, "type-to-clause", true),
    (
        FeatureRuleKey::UnstringStatement,
        "unstring-statement",
        true,
    ),
    (FeatureRuleKey::UsageType, "usage-type", true),
    (FeatureRuleKey::UseForDebugging, "use-for-debugging", true),
    (FeatureRuleKey::Utf8Literals, "utf8-literals", true),
    (FeatureRuleKey::Utf8Usage, "utf8-usage", true),
    (
        FeatureRuleKey::ValidateStatement,
        "validate-statement",
        true,
    ),
    (FeatureRuleKey::ValueOfClause, "value-of-clause", true),
    (FeatureRuleKey::VsamStatus, "vsam-status", true),
    (FeatureRuleKey::WordContinuation, "word-continuation", true),
    (
        FeatureRuleKey::XmlGenerateExtraPhrases,
        "xml-generate-extra-phrases",
        true,
    ),
    (
        FeatureRuleKey::ZeroLengthLiterals,
        "zero-length-literals",
        true,
    ),
];

impl FeatureRuleKey {
    /// Parses any `.conf` or CLI `-f` feature tag into its [`FeatureRuleKey`].
    ///
    /// # Arguments
    ///
    /// * `tag` - Lowercase hyphenated tag name.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        FEATURE_RULE_TABLE
            .binary_search_by_key(&tag, |&(_, name, _)| name)
            .ok()
            .and_then(|idx| FEATURE_RULE_TABLE.get(idx).map(|&(k, _, _)| k))
    }

    /// Parses strictly a `.conf` feature-disposition tag into its [`FeatureRuleKey`].
    ///
    /// # Arguments
    ///
    /// * `tag` - Lowercase hyphenated `.conf` tag name.
    #[must_use]
    pub fn from_conf_tag(tag: &str) -> Option<Self> {
        FEATURE_RULE_TABLE
            .binary_search_by_key(&tag, |&(_, name, _)| name)
            .ok()
            .and_then(|idx| FEATURE_RULE_TABLE.get(idx))
            .and_then(|&(k, _, is_conf)| is_conf.then_some(k))
    }

    /// Returns the canonical lowercase hyphenated tag string for this key.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        FEATURE_RULE_TABLE
            .get(self as usize)
            .map_or("", |&(_, name, _)| name)
    }
}

impl fmt::Display for FeatureRuleKey {
    /// Formats this feature rule key as its canonical hyphenated `.conf` tag.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests verifying [`FeatureRuleKey`] table ordering, round-trips, and policy bitmasks.

    use super::{
        DeadCodePolicy, DriverDialectFlag, DriverDialectFlags, DumpDivisionScope,
        DumpDivisionsMask, FEATURE_RULE_TABLE, FastComparePolicy, FeatureRuleKey,
        FileFormatProfile, MemoryCheckPolicy, RecursiveCheckPolicy,
    };

    /// Verifies that every [`FeatureRuleKey`] round-trips through `as_str`, `Display`, `from_tag`, and `from_conf_tag`.
    ///
    /// # Panics
    ///
    /// Panics if any table entry is unsorted or fails round-trip conversion.
    #[test]
    fn feature_rule_keys_and_policy_masks_roundtrip() {
        for (idx, &(key, name, is_conf)) in FEATURE_RULE_TABLE.iter().enumerate() {
            assert_eq!(key as usize, idx);
            assert_eq!(key.as_str(), name);
            assert_eq!(key.to_string(), name);
            assert_eq!(FeatureRuleKey::from_tag(name), Some(key));
            assert_eq!(FeatureRuleKey::from_conf_tag(name), is_conf.then_some(key));
        }
        assert_eq!(FeatureRuleKey::from_tag("no-such-rule"), None);
        assert_eq!(FeatureRuleKey::from_conf_tag("no-such-rule"), None);

        let mut dmask = DumpDivisionsMask::default();
        assert!(!dmask.is_enabled());
        for (tok, sc) in [
            ("fd", DumpDivisionScope::File),
            ("ws", DumpDivisionScope::WorkingStorage),
            ("lo", DumpDivisionScope::LocalStorage),
            ("ls", DumpDivisionScope::Linkage),
            ("sc", DumpDivisionScope::Screen),
        ] {
            assert_eq!(DumpDivisionScope::from_token(tok), Some(sc));
            dmask.enable_scope(sc);
            assert!(dmask.contains(sc));
            dmask.disable_scope(sc);
            assert!(!dmask.contains(sc));
        }
        assert_eq!(DumpDivisionScope::from_token("xx"), None);
        dmask.enable_all();
        assert_eq!(dmask, DumpDivisionsMask::ALL);
        dmask.clear_all();
        assert_eq!(dmask, DumpDivisionsMask::NONE);

        let mut dflags = DriverDialectFlags::default();
        for fl in [
            DriverDialectFlag::GcobolFlavor,
            DriverDialectFlag::ExecutableMain,
            DriverDialectFlag::HasCallfh,
            DriverDialectFlag::DiagShowOption,
            DriverDialectFlag::SuppressDialectWarnings,
            DriverDialectFlag::ExplicitWarnUnsupported,
            DriverDialectFlag::CobcFlavor,
        ] {
            assert!(!dflags.contains(fl));
            dflags.set(fl, true);
            assert!(dflags.contains(fl));
            dflags.set(fl, false);
            assert!(!dflags.contains(fl));
        }

        assert_eq!(
            FileFormatProfile::default(),
            FileFormatProfile::DefaultDialect
        );
        assert_eq!(
            RecursiveCheckPolicy::default(),
            RecursiveCheckPolicy::Enforced
        );
        assert_eq!(MemoryCheckPolicy::default(), MemoryCheckPolicy::Disabled);
        assert_eq!(DeadCodePolicy::default(), DeadCodePolicy::RemoveUnreachable);
        assert_eq!(FastComparePolicy::default(), FastComparePolicy::Enabled);
    }
}
