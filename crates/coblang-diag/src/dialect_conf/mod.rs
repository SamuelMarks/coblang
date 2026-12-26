//! Strongly-typed COBOL dialect policies and clean-room `.conf` configuration loader.

/// Submodule `cli_overrides` of `dialect_conf`.
mod cli_overrides;
/// Submodule `era_presets` of `dialect_conf`.
mod era_presets;
/// Submodule `parser` of `dialect_conf`.
mod parser;
/// Submodule `types` of `dialect_conf`.
mod types;

use coblang_common::{
    CodepageId, Dialect, PointerByteWidth, SourceFormat, StandardEra, TargetArch, TargetDataModel,
    TargetOsFamily,
};
use std::collections::{BTreeMap, BTreeSet};

/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';

/// Tab-separated `include` directive prefix.
const INCLUDE_TAB: &str = "include\u{0009}";

/// Tab-separated `includeif` optional directive prefix.
const INCLUDEIF_TAB: &str = "includeif\u{0009}";

/// Endianness of `USAGE BINARY` / `COMP` / `COMP-4` storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryByteOrder {
    /// Host CPU native byte order (`native`).
    Native,
    /// Network / mainframe big-endian byte order (`big-endian`).
    BigEndian,
}

/// Storage byte-width allocation policy for `USAGE BINARY` (`binary-size`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinarySizePolicy {
    /// Allocate 1, 2, 4, or 8 bytes according to digit capacity (`1-2-4-8`).
    OneTwoFourEight,
    /// Traditional IBM S/390 allocation of 2, 4, or 8 bytes (`2-4-8`).
    TwoFourEight,
    /// Exact minimal byte count 1..=8 (`1--8`).
    OneToEight,
}

/// High-order decimal truncation policy for `USAGE BINARY` targets (`binary-truncate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TruncationMode {
    /// Truncate to `PICTURE` decimal power of ten (`yes`).
    TruncateToPic,
    /// Allow full native binary bit width (`no` / `-fnotrunc`).
    NoTrunc,
}

/// Numeric `DISPLAY` formatting convention (`pretty-display`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayFormatMode {
    /// Strict ISO `PICTURE`-digit formatting (`Cobol85`..`Cobol2023`).
    IsoStandard,
    /// `GnuCOBOL` human-friendly sign/decimal formatting (`pretty-display: yes`).
    GnuPretty,
    /// `GnuCOBOL` raw zoned & full hardware-digit binary formatting (`pretty-display: no` / `-fnotrunc`).
    GnuHardware,
}

/// Zoned decimal embedded overpunch sign table (`-fsign=ascii` vs `-fsign=ebcdic`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplaySignMode {
    /// `GnuCOBOL` ASCII sign table (`'0'..'9'` positive, `'p'..'y'` negative).
    Ascii,
    /// COBOL-85 / IBM EBCDIC-mapped overpunch table (`'{'`,`'A'..'I'` positive, `'}'`,`'J'..'R'` negative).
    Ebcdic,
}

/// Legality of complex `OCCURS DEPENDING ON` layouts (`complex-odo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OdoComplexity {
    /// Standard ISO trailing-only simple `ODO` (`no`).
    SimpleIsoOnly,
    /// Variably-located / nested `ODO` items permitted (`yes`).
    ComplexAllowed,
}

/// Variably-located field offset sliding policy (`odoslide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OdoSlidePolicy {
    /// Keep subordinate fields at their maximum static offsets (`no`).
    FixedMaxOffsets,
    /// Slide siblings following an `OCCURS DEPENDING ON` table (`yes` / `ibm`).
    SlideVariablyLocated,
}

/// Default program collating sequence when `OBJECT-COMPUTER` omits `PROGRAM COLLATING SEQUENCE` (`default-colseq`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DefaultColSeqMode {
    /// Host ASCII / native byte order (`ascii` / `native`).
    AsciiNative,
    /// EBCDIC collation order (`ebcdic`).
    Ebcdic,
}

/// Runtime fatal bounds-check toggle for `EC-BOUND-*` categories (`-debug` / `-fec=` / `-fno-ec=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundCheckToggle {
    /// Bounds check disabled by default unless enabled inline via `>>TURN` / `$SET`.
    Disabled,
    /// Bounds check enabled with `libcob`-compatible diagnostic abort (`exit 1`).
    EnabledFatal,
    /// Bounds check enabled with non-fatal EC status recording (`FUNCTION EXCEPTION-STATUS`).
    EnabledNonFatal,
}

/// Runtime `OCCURS DEPENDING ON` subscript upper-bound policy (`-fsubscript-check=full|max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SubscriptCheckScope {
    /// Validate subscripts against the active runtime `DEPENDING ON` count (`full`).
    #[default]
    FullOdo,
    /// Validate subscripts only against the static maximum occurrence count (`max`).
    MaxStatic,
}

/// Runtime zero-length reference-modification policy (`-fref-mod-zero-length` / `>>REF-MOD-ZERO-LENGTH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RefModZeroLengthPolicy {
    /// Reject length `0` under `EC-BOUND-REF-MOD` (`no`).
    #[default]
    Forbidden,
    /// Permit length `0` (`X(off:0)` yields empty slice) (`yes`).
    Allowed,
}

/// Initial per-category `EC-BOUND-*` state derived from CLI flags (`-debug`, `-fec=`, `-fno-ec=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InitialBoundsChecks {
    /// Subscript range checking (`EC-BOUND-SUBSCRIPT`).
    pub subscript: BoundCheckToggle,
    /// Subscript upper-bound scope (`full` ODO vs `max` static).
    pub subscript_scope: SubscriptCheckScope,
    /// `OCCURS DEPENDING ON` object range checking (`EC-BOUND-ODO`).
    pub odo: BoundCheckToggle,
    /// Reference-modification offset/length checking (`EC-BOUND-REF-MOD`).
    pub refmod: BoundCheckToggle,
    /// Zero-length reference-modification allowance (`ref-mod-zero-length`).
    pub ref_mod_zero_length: RefModZeroLengthPolicy,
}

/// Compile-time constant expression folding policy (`-fconstant-folding` / `-fno-constant-folding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConstantFoldingMode {
    /// Fold constant arithmetic and relational expressions at compile time (`yes`).
    Enabled,
    /// Disable compile-time arithmetic constant folding (`no`).
    Disabled,
}

/// Legality of `REDEFINES` targeting another `REDEFINES` entry (`indirect-redefines`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RedefinesChainPolicy {
    /// Must directly reference the original non-redefining entry (`no`).
    DirectOnly,
    /// Indirect chained `REDEFINES` permitted (`yes`).
    IndirectAllowed,
}

/// Parser strictness for minor vendor syntax relaxations (`relax-syntax-checks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelaxedSyntaxMode {
    /// Standard grammar enforcement.
    Strict,
    /// Relaxed vendor compatibility grammar (`-frelax-syntax-checks`).
    Relaxed,
}

/// `LINKAGE SECTION` parameter stickiness (`sticky-linkage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StickyLinkageMode {
    /// Standard positional `USING` binding only (`no`).
    Disabled,
    /// Retain prior `ENTRY` linkage bindings when omitted (`yes`).
    Sticky,
}

/// Out-of-line `PERFORM` frame return discipline (`perform-osvs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PerformReturnStyle {
    /// Standard ISO stack-disciplined `PERFORM` return (`no`).
    IsoStack,
    /// IBM OS/VS continuation-slot `PERFORM` semantics (`yes`).
    OsVsContinuation,
}

/// Default `ASSIGN TO` name resolution convention (`assign-clause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssignClauseDefault {
    /// Resolve unquoted names as dynamic variables or literals (`dynamic`).
    Dynamic,
    /// Resolve via environment variable mapping (`external` / `ibm`).
    External,
    /// Micro Focus `ASSIGN` resolution (`mf`).
    MicroFocus,
}

/// Per-feature dialect support disposition in `.conf` files (`ok`, `warning`, `error`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FeatureDisposition {
    /// Supported silently (`ok` / `yes`).
    Ok,
    /// Supported with a general warning (`warning`).
    Warning,
    /// Supported with an `-Warchaic` warning (`archaic`).
    Archaic,
    /// Supported with an `-Wobsolete` warning (`obsolete`).
    Obsolete,
    /// Parsed and ignored without effect (`skip` / `ignore`).
    Ignore,
    /// Rejected as a syntax/semantic error (`error` / `no`).
    Error,
    /// Rejected as non-conforming under the active standard (`unconformable`).
    Unconformable,
}

/// Policy controlling whether `DECIMAL-POINT IS COMMA` applies inside `XML`/`JSON` output (`dpc-in-data`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DpcInDataMode {
    /// Emit `.` for both `XML GENERATE` and `JSON GENERATE` (`none`).
    #[default]
    None,
    /// Emit `,` inside `XML GENERATE` when `DECIMAL-POINT IS COMMA` (`xml`).
    Xml,
    /// Emit `,` inside `JSON GENERATE` when `DECIMAL-POINT IS COMMA` (`json`).
    Json,
    /// Emit `,` inside both `XML GENERATE` and `JSON GENERATE` when `DECIMAL-POINT IS COMMA` (`all`).
    All,
}

/// Policy controlling `XML PARSE` event stream compatibility (`xml-parse-xmlss`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum XmlParseMode {
    /// Modern XML System Services mode (`-fxml-parse-xmlss`, emits `END-OF-INPUT` & namespace events).
    #[default]
    Xmlss,
    /// Legacy compatibility mode (`-fno-xml-parse-xmlss`).
    Compat,
}

/// CLI/configuration policy importing intrinsic functions without the `FUNCTION` keyword (`-fintrinsics=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CliIntrinsicImportMode {
    /// Only intrinsics declared in `REPOSITORY` may be invoked without `FUNCTION`.
    #[default]
    None,
    /// Every enabled intrinsic may be invoked without `FUNCTION` (`-fintrinsics=ALL`).
    All,
    /// Specific intrinsics listed in `DialectConfig::bare_intrinsics_set` may omit `FUNCTION`.
    Listed,
}

/// Vendor compatibility rule set governing `SCREEN SECTION` clauses (`-fscreen-section-rules=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScreenSectionRules {
    /// `GnuCOBOL` superset (`gc`).
    #[default]
    Gc,
    /// Strict ISO/IEC 1989:2002+ `SCREEN SECTION` (`std`).
    Std,
    /// ACUCOBOL-GT `SCREEN SECTION` (`acu`).
    Acu,
    /// Micro Focus `SCREEN SECTION` (`mf`).
    Mf,
    /// RM/COBOL `SCREEN SECTION` (`rm`).
    Rm,
    /// X/Open `SCREEN SECTION` (`xopen`).
    Xopen,
}

/// Severity policy for conflicting `SCREEN` / extended `DISPLAY` / `ACCEPT` clauses (`-frelax-syntax-checks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScreenConflictPolicy {
    /// Emit errors on conflicting clauses (default).
    #[default]
    StrictError,
    /// Downgrade conflicting screen clauses to warnings (`-frelax-syntax-checks`).
    RelaxedWarning,
}

/// Copybook filename case-folding policy (`-ffold-copy=lower|upper`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CopyFoldMode {
    /// Preserve original copybook token casing (`none`).
    #[default]
    Preserve,
    /// Fold copybook name to ASCII lowercase (`lower`).
    Lower,
    /// Fold copybook name to ASCII uppercase (`upper`).
    Upper,
}

/// Disposition of string literals in `LEADING` / `TRAILING` partial replacements (`partial-replace-when-literal-src`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PartialReplaceLiteralMode {
    /// Allow literal partial replacement while skipping full-word matches (`skip` / `default`).
    #[default]
    SkipSameLength,
    /// Allow literal partial replacement including full-word matches (`ok`).
    DefaultOk,
    /// Emit error on literal in `LEADING`/`TRAILING` (`error`).
    Error,
    /// Emit dialect unconformable error on literal in `LEADING`/`TRAILING` (`unconformable`).
    Unconformable,
    /// Emit warning on literal in `LEADING`/`TRAILING` (`warning` / `obsolete` / `archaic`).
    Warning,
}

/// Tracks whether `-frelax-syntax-checks` or a non-strict vendor dialect explicitly enabled syntax relaxation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExplicitSyntaxRelaxation {
    /// Standard dialect rules (`-std=gnu`, `-std=cobol*`, `-std=*-strict`, `-fno-relax-syntax-checks`).
    #[default]
    DefaultStandard,
    /// Explicitly relaxed syntax (`-frelax-syntax-checks` or non-strict `-std=ibm`/`mf`/`bs2000`/`acu`/`xopen`).
    ExplicitlyRelaxed,
}

/// Fixed-format Area A / Area B placement enforcement policy (`-fareacheck` / `areacheck`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AreaCheckMode {
    /// Do not enforce Area A / Area B header and statement placement.
    #[default]
    Disabled,
    /// Emit layout warnings on Area A / Area B placement violations.
    Warn,
    /// Emit hard errors on Area A / Area B placement violations.
    Error,
}

/// Specific vendor or ISO reference-format dialect variant selected via `.conf` or `-fformat=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SourceFormatVariant {
    /// Inherit the CLI `SourceFormat` default for the active base [`Dialect`].
    #[default]
    Default,
    /// Standard 72-column fixed reference format (`fixed`).
    Fixed,
    /// Strict COBOL-85 72-column fixed reference format (`cobol85`).
    Cobol85,
    /// Variable-length fixed-column-7 reference format without col-72 truncation (`variable`).
    Variable,
    /// Extended 255-column card fixed format (`xcard`).
    XCard,
    /// Extended 255-column CRT fixed format (`crt`).
    Crt,
    /// ISO 2002+ free format where `*>` introduces comments and col-1 `*` is multiplication (`free`).
    IsoFree,
    /// X/Open / Micro Focus free format where col-1 `*`/`/` is comment and `D` is debug (`xopen`, `mf`).
    XOpen,
    /// GCOS `COBOLX` free format where col-1 `*`/`/` is comment, `-` is continuation, and `D` is debug.
    CobolX,
    /// ACUCOBOL-GT terminal format where col-1 `*`/`/` is comment, `\D`/`D` is debug, and `+`/`&` continues.
    Terminal,
    /// Automatic per-file reference-format heuristic (`auto`).
    Auto,
}

/// Complete strongly-typed compiler dialect configuration profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialectConfig {
    /// Base [`Dialect`] preset.
    pub base_dialect: Dialect,
    /// Human-readable configuration profile name (`name:` in `.conf`).
    pub profile_name: String,
    /// Tab stop width in fixed/free source normalization (`tab-width`, default `8`).
    pub tab_width: u8,
    /// Optional explicit multi-stop tab widths (`-ftab-width=6,1,4`).
    pub tab_stops: Vec<u8>,
    /// Optional `.conf` / `-fformat=` source format override.
    pub source_format_override: Option<SourceFormat>,
    /// Detailed vendor/ISO reference format variant (`variable`, `xopen`, `cobolx`, `terminal`, etc.).
    pub format_variant: SourceFormatVariant,
    /// Copybook name case-folding mode (`-ffold-copy=lower|upper`).
    pub fold_copy: CopyFoldMode,
    /// Partial-replacement literal policy (`partial-replace-when-literal-src`).
    pub partial_replace_literal_src: PartialReplaceLiteralMode,
    /// Copybooks prepended to each input source via `--copy <book>`.
    pub pre_copybooks: Vec<String>,
    /// Fixed-format Area A / Area B placement diagnostic mode (`areacheck`).
    pub area_check: AreaCheckMode,
    /// Rightmost code column in fixed format (`text-column`, default `72`).
    pub text_column: u16,
    /// Maximum identifier length (`word-length`, `31` in COBOL-85/IBM, `63` in ISO/Gnu).
    pub max_word_length: u16,
    /// Maximum alphanumeric literal byte length (`literal-length`, `160` in COBOL-85, `8191` otherwise).
    pub max_literal_length: u32,
    /// Maximum numeric `PICTURE` digit positions (`18` in strict COBOL-85, `38` otherwise).
    pub max_pic_digits: u8,
    /// `USAGE BINARY` byte order.
    pub binary_byteorder: BinaryByteOrder,
    /// Target architecture (`X86_64`, `Aarch64`, `Wasm32`, `Wasm64`, or `Other`).
    pub target_arch: TargetArch,
    /// Target operating-system family (`Linux`, `MacOs`, `Windows`, `Wasi`, `WasmFreestanding`, or `OtherUnix`).
    pub target_os: TargetOsFamily,
    /// Target C-interoperability data model (`Ilp32` on `wasm32`, `Lp64` on 64-bit Unix/`wasm64`, `Llp64` on Windows MSVC).
    pub data_model: TargetDataModel,
    /// Target pointer, `PROGRAM-POINTER`, `INDEX`, and `OBJECT REFERENCE` byte width (`4` on `wasm32`, `8` on 64-bit).
    pub pointer_width: PointerByteWidth,
    /// `USAGE BINARY` storage width policy.
    pub binary_size: BinarySizePolicy,
    /// `USAGE BINARY` decimal truncation mode.
    pub binary_truncate: TruncationMode,
    /// Numeric `DISPLAY` formatting mode.
    pub pretty_display: DisplayFormatMode,
    /// Zoned decimal embedded overpunch sign convention (`-fsign=ascii|ebcdic`).
    pub display_sign: DisplaySignMode,
    /// Complex `OCCURS DEPENDING ON` policy.
    pub complex_odo: OdoComplexity,
    /// Variably-located sibling `ODOSLIDE` policy (`odoslide`).
    pub odo_slide: OdoSlidePolicy,
    /// Default non-numeric collating sequence (`-fdefault-colseq=`).
    pub default_colseq: DefaultColSeqMode,
    /// Default indexed-file key collating sequence (`-fdefault-file-colseq=`).
    pub default_file_colseq: DefaultColSeqMode,
    /// Runtime internal `USAGE DISPLAY` character set (`Ascii` vs `-finternal-ebcdic`).
    pub internal_charset: crate::ebcdic_table::InternalCharsetMode,
    /// Active paired 256-byte EBCDIC<->ASCII translation tables (`-febcdic-table=`).
    pub ebcdic_tables: crate::ebcdic_table::EbcdicTranslationTables,
    /// Source-file input character encoding (`-finput-charset=`, default `Utf8`).
    pub input_codepage: CodepageId,
    /// Runtime execution alphanumeric character encoding (`-fexec-charset=`, default `Utf8`).
    pub exec_codepage: CodepageId,
    /// Runtime execution `USAGE NATIONAL` character encoding (`-fexec-national-charset=`, default `Utf16Be`).
    pub exec_national_codepage: CodepageId,
    /// Initial `EC-BOUND-*` runtime checking toggles (`-debug` / `-fec=` / `-fno-ec=`).
    pub bounds_checks: InitialBoundsChecks,
    /// Chained `REDEFINES` policy.
    pub indirect_redefines: RedefinesChainPolicy,
    /// Disposition of `REDEFINES` entries larger than the redefined target (`larger-redefines`).
    pub larger_redefines: FeatureDisposition,
    /// Relaxed syntax check mode.
    pub relaxed_syntax: RelaxedSyntaxMode,
    /// Explicit `-frelax-syntax-checks` / non-strict vendor dialect flag.
    pub explicit_relax_syntax: ExplicitSyntaxRelaxation,
    /// Compile-time constant expression folding mode (`constant-folding`).
    pub constant_folding: ConstantFoldingMode,
    /// Sticky linkage mode.
    pub sticky_linkage: StickyLinkageMode,
    /// Out-of-line `PERFORM` continuation style.
    pub perform_style: PerformReturnStyle,
    /// Default `ASSIGN` mapping convention.
    pub assign_clause: AssignClauseDefault,
    /// Optional `-fdefaultbyte` / `defaultbyte:` fill byte (`0..=255`) for uninitialized storage and `ALLOCATE`.
    pub default_byte: Option<u8>,
    /// `DECIMAL-POINT IS COMMA` policy inside `XML`/`JSON` generation (`-fdpc-in-data=`).
    pub dpc_in_data: DpcInDataMode,
    /// `XML PARSE` event stream compatibility mode (`-fxml-parse-xmlss` / `-fno-xml-parse-xmlss`).
    pub xml_parse_mode: XmlParseMode,
    /// CLI bare intrinsic import mode (`-fintrinsics=ALL` or `-fintrinsics=name1,name2`).
    pub cli_intrinsics_mode: CliIntrinsicImportMode,
    /// Uppercase intrinsic names imported without `FUNCTION` when `cli_intrinsics_mode == Listed`.
    pub bare_intrinsics_set: BTreeSet<String>,
    /// Uppercase intrinsic names explicitly disabled via `-fnot-intrinsic=` or `.conf`.
    pub disabled_intrinsics: BTreeSet<String>,
    /// Active `SCREEN SECTION` vendor compatibility rule set (`-fscreen-section-rules=`).
    pub screen_section_rules: ScreenSectionRules,
    /// Severity policy for conflicting `SCREEN` clauses (`-frelax-syntax-checks`).
    pub screen_conflict_policy: ScreenConflictPolicy,
    /// Optional dialect-enabled special registers (`-fregister=LIN,COL`).
    pub custom_registers: BTreeSet<String>,
    /// Uppercase special registers explicitly disabled via `-fnot-register=` or `not-register:`.
    pub disabled_registers: BTreeSet<String>,
    /// Uppercase words explicitly added via `-freserved=` / `reserved:`.
    pub explicit_reserved_words: BTreeSet<String>,
    /// Uppercase words explicitly unreserved via `-fnot-reserved=` / `not-reserved:`.
    pub explicit_not_reserved_words: BTreeSet<String>,
    /// Uppercase reserved words active in this dialect.
    pub reserved_words: BTreeSet<String>,
    /// Uppercase context-sensitive words active in this dialect (usable as user-defined identifiers).
    pub context_sensitive_words: BTreeSet<String>,
    /// Vendor file-organization format override (`file-format:`).
    pub file_format_profile: crate::feature_rules::FileFormatProfile,
    /// Recursive active-program re-entry check policy (`recursive-check:`).
    pub recursive_check_policy: crate::feature_rules::RecursiveCheckPolicy,
    /// Working-Storage / pointer memory-bounds canary policy (`-fmemory-check`).
    pub memory_check_policy: crate::feature_rules::MemoryCheckPolicy,
    /// Data Division abort-dump scope bitmask (`-fdump`).
    pub dump_divisions_mask: crate::feature_rules::DumpDivisionsMask,
    /// Unreachable branch elimination policy (`-fremove-unreachable`).
    pub dead_code_policy: crate::feature_rules::DeadCodePolicy,
    /// Algebraic numeric fast-comparison policy (`-ffast-compare`).
    pub fast_compare_policy: crate::feature_rules::FastComparePolicy,
    /// Driver-level invocation flags (`gcobol`, `-x`, `-fcallfh`, `-Wno-dialect`, `-Wunsupported`).
    pub driver_flags: crate::feature_rules::DriverDialectFlags,
    /// Strongly-typed `.conf` and `-f` feature dispositions keyed by [`crate::FeatureRuleKey`].
    pub feature_rules: BTreeMap<crate::feature_rules::FeatureRuleKey, FeatureDisposition>,
}

/// Declarative chronological standard capability profile across all 10 formal COBOL standards (`1960`–`2023`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardEraProfile {
    /// Active chronological [`StandardEra`].
    pub era: StandardEra,
    /// Default fixed-format Area A / Area B placement diagnostic mode.
    pub area_check: AreaCheckMode,
    /// Maximum user-defined word length (`30` in `1960`–`1985`, `31` in `2002`–`2023`).
    pub max_word_length: u16,
    /// Maximum alphanumeric literal byte length (`120` in `1960`–`1974`, `160` in `1985`, `8191` in `2002`–`2023`).
    pub max_literal_length: u32,
    /// Maximum fixed-point numeric `PICTURE` digit count (`18` in `1960`–`1985`, `31` in `2002`–`2023`).
    pub max_pic_digits: u8,
    /// Policy for `REDEFINES` items larger than the redefined storage.
    pub larger_redefines: FeatureDisposition,
    /// Default `SCREEN SECTION` rule profile.
    pub screen_section_rules: ScreenSectionRules,
    /// `CONSTANT SECTION` disposition (`Ok` in `1960`–`1965`, `Unconformable` from `1968` onward).
    pub constant_section: FeatureDisposition,
    /// `NOTE` comment verb/paragraph disposition (`Ok` in `1960`–`1968`, `Unconformable` from `1974` onward).
    pub note_statement: FeatureDisposition,
    /// `EXAMINE` verb disposition (`Ok` in `1960`–`1968`, `Obsolete` in `1974`, `Unconformable` from `1985` onward).
    pub examine_statement: FeatureDisposition,
    /// Level-`66` `RENAMES` clause disposition (`Ok` from `COBOL-61` onward).
    pub renames_clause: FeatureDisposition,
    /// `SORT` verb and `SD` disposition (`Ok` from `COBOL-61 Extended` onward).
    pub sort_statement: FeatureDisposition,
    /// Declarative `REPORT SECTION` / `RD` disposition (`Ok` from `COBOL-61 Extended` onward).
    pub report_writer: FeatureDisposition,
    /// `OCCURS ... INDEXED BY` disposition (`Ok` from `COBOL-65` onward).
    pub indexed_by_clause: FeatureDisposition,
    /// Linear `SEARCH` and binary `SEARCH ALL` disposition (`Ok` from `COBOL-65` onward).
    pub search_statement: FeatureDisposition,
    /// `COPY` library inclusion disposition (`Ok` from `COBOL-65` onward).
    pub copy_statement: FeatureDisposition,
    /// Inter-program `CALL` disposition (`Ok` from `COBOL-68` onward).
    pub call_statement: FeatureDisposition,
    /// Legacy Communications Module (`CD`, `ENABLE`, `DISABLE`, `PURGE`, `SEND`, `RECEIVE`) disposition.
    pub communication_section: FeatureDisposition,
    /// `INSPECT` verb disposition (`Ok` from `COBOL-74` onward).
    pub inspect_statement: FeatureDisposition,
    /// `STRING` verb disposition (`Ok` from `COBOL-74` onward).
    pub string_statement: FeatureDisposition,
    /// `UNSTRING` verb disposition (`Ok` from `COBOL-74` onward).
    pub unstring_statement: FeatureDisposition,
    /// `MERGE` verb disposition (`Ok` from `COBOL-74` onward).
    pub merge_statement: FeatureDisposition,
    /// `ORGANIZATION IS INDEXED` (`ISAM`) disposition (`Ok` from `COBOL-74` onward).
    pub indexed_organization: FeatureDisposition,
    /// Explicit `END-IF`..`END-WRITE` scope-terminator disposition (`Ok` from `COBOL-85` onward).
    pub scope_terminators: FeatureDisposition,
    /// `EVALUATE` verb disposition (`Ok` from `COBOL-85` onward).
    pub evaluate_statement: FeatureDisposition,
    /// `INITIALIZE` verb disposition (`Ok` from `COBOL-85` onward).
    pub initialize_statement: FeatureDisposition,
    /// `(offset:length)` reference-modification disposition (`Ok` from `COBOL-85` onward).
    pub reference_modification: FeatureDisposition,
    /// Phase-2 `REPLACE` pseudo-text statement disposition (`Ok` from `COBOL-85` onward).
    pub replace_statement: FeatureDisposition,
    /// Free Reference Format (`>>SOURCE FORMAT IS FREE`) disposition (`Ok` from `COBOL-2002` onward).
    pub free_format: FeatureDisposition,
    /// Object-Oriented COBOL (`CLASS-ID`, `INTERFACE-ID`, `INVOKE`) disposition (`Ok` from `COBOL-2002` onward).
    pub oo_cobol: FeatureDisposition,
    /// `USAGE NATIONAL` (`UTF-16`) disposition (`Ok` from `COBOL-2002` onward).
    pub national_usage: FeatureDisposition,
    /// `ALLOCATE` and `FREE` dynamic memory verb disposition (`Ok` from `COBOL-2002` onward).
    pub allocate_statement: FeatureDisposition,
    /// `EC-*` `RAISE` / `RESUME` structured exception disposition (`Ok` from `COBOL-2002` onward).
    pub ec_exception: FeatureDisposition,
    /// `FUNCTION-ID` user-defined function disposition (`Ok` from `COBOL-2002` onward).
    pub function_id: FeatureDisposition,
    /// Micro Focus `USAGE type-name` disposition (`Unconformable` across all ISO standards).
    pub usage_type: FeatureDisposition,
    /// ISO 2002+ `TYPE [TO] type-name` / `IS TYPEDEF` disposition (`Ok` from `COBOL-2002` onward).
    pub type_to_clause: FeatureDisposition,
    /// IEEE 754-2008 `FLOAT-DECIMAL-16` / `FLOAT-DECIMAL-34` disposition (`Ok` from `COBOL-2014` onward).
    pub float_decimal_usage: FeatureDisposition,
    /// `VALIDATE` verb disposition (`Ok` from `COBOL-2002` onward).
    pub validate_statement: FeatureDisposition,
    /// Native `PIC U` / `USAGE UTF-8` disposition (`Ok` in `COBOL-2023`).
    pub utf8_usage: FeatureDisposition,
    /// `U"..."` / `UX"..."` UTF-8 literal disposition (`Ok` in `COBOL-2023`).
    pub utf8_literals: FeatureDisposition,
    /// `JSON PARSE` / `JSON GENERATE` disposition (`Ok` in `COBOL-2023`).
    pub json_statement: FeatureDisposition,
    /// `CONTINUE AFTER <seconds> SECONDS` disposition (`Ok` in `COBOL-2023`).
    pub continue_after: FeatureDisposition,
    /// Transactional `COMMIT` and `ROLLBACK` statement disposition (`Ok` in `COBOL-2023`).
    pub transaction_statement: FeatureDisposition,
}

/// Case-folding policy for dynamic `CALL` symbol lookup in runtime `.cfg` files (`COB_LOAD_CASE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RuntimeLoadCase {
    /// Preserve symbol case (`0` / `NONE`).
    #[default]
    Preserve,
    /// Fold dynamic call target names to lowercase (`1` / `LOWER`).
    Lower,
    /// Fold dynamic call target names to uppercase (`2` / `UPPER`).
    Upper,
}

/// Shared-object unloading policy for `CANCEL` in runtime `.cfg` files (`COB_PHYSICAL_CANCEL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PhysicalCancelMode {
    /// Reset module state logically while retaining loaded shared object (`false` / `0`).
    #[default]
    LogicalOnly,
    /// Physically unload dynamically loaded shared objects on `CANCEL` (`true` / `1`).
    PhysicalUnload,
}

/// Strongly-typed boolean runtime configuration flag (`COB_*` `.cfg` boolean tags).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeBoolFlag {
    /// `COB_PHYSICAL_CANCEL` (`physical_cancel`).
    PhysicalCancel,
    /// `COB_CORE_ON_ERROR` (`core_on_error`).
    CoreOnError,
    /// `COB_REDIRECT_DISPLAY` (`redirect_display`).
    RedirectDisplay,
    /// `COB_LS_NULLS` (`ls_nulls`).
    LsNulls,
    /// `COB_LS_SPLIT` (`ls_split`).
    LsSplit,
    /// `COB_LS_VALIDATE` (`ls_validate`).
    LsValidate,
    /// `COB_LS_FIXED` (`ls_fixed`).
    LsFixed,
    /// `COB_SYNC` (`sync`).
    Sync,
    /// `COB_UNIX_LF` (`unix_lf`).
    UnixLf,
    /// `COB_DISPLAY_WARN` (`display_warn`).
    DisplayWarn,
    /// `COB_LEGACY` (`legacy`).
    Legacy,
    /// `COB_BELL` (`bell`).
    Bell,
}

/// Compact bitmask storing configured [`RuntimeBoolFlag`] states and explicit-presence bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RuntimeBoolFlags {
    /// Bitmask of flags explicitly assigned in `.cfg`.
    configured_bits: u16,
    /// Bitmask of flags whose assigned value is `true`.
    enabled_bits: u16,
}

/// Strongly-typed key classification for GnuCOBOL-compatible runtime `.cfg` directives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeConfigKey {
    /// `setenv NAME=VALUE` environment override.
    SetEnv,
    /// `unsetenv NAME` environment removal.
    UnsetEnv,
    /// `physical_cancel` / `COB_PHYSICAL_CANCEL`.
    PhysicalCancel,
    /// `load_case` / `COB_LOAD_CASE`.
    LoadCase,
    /// `varseq_format` / `COB_VARSEQ_FORMAT`.
    VarseqFormat,
    /// `pre_load` / `COB_PRE_LOAD`.
    PreLoad,
    /// `library_path` / `COB_LIBRARY_PATH`.
    LibraryPath,
    /// Boolean runtime option (`core_on_error`, `ls_nulls`, `bell`, etc.).
    BoolFlag(RuntimeBoolFlag),
    /// `sort_chunk` / `COB_SORT_CHUNK`.
    SortChunk,
    /// `sort_memory` / `COB_SORT_MEMORY`.
    SortMemory,
    /// `dump_width` / `COB_DUMP_WIDTH`.
    DumpWidth,
    /// `file_path` / `COB_FILE_PATH`.
    FilePath,
    /// `trace_file` / `COB_TRACE_FILE`.
    TraceFile,
    /// `trace_format` / `COB_TRACE_FORMAT`.
    TraceFormat,
    /// `core_filename` / `COB_CORE_FILENAME`.
    CoreFilename,
    /// `dump_file` / `COB_DUMP_FILE`.
    DumpFile,
    /// `display_print_pipe` / `COB_DISPLAY_PRINT_PIPE`.
    DisplayPrintPipe,
    /// `display_print_file` / `COB_DISPLAY_PRINT_FILE`.
    DisplayPrintFile,
    /// `display_punch_file` / `COB_DISPLAY_PUNCH_FILE`.
    DisplayPunchFile,
}

/// Validated GnuCOBOL-compatible runtime configuration profile (`.cfg` / `COB_RUNTIME_CONFIG`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeConfig {
    /// Shared-object unloading mode on `CANCEL` (`physical_cancel`).
    pub physical_cancel: PhysicalCancelMode,
    /// Dynamic call case-folding policy (`load_case`).
    pub load_case: RuntimeLoadCase,
    /// Variable-length sequential record header format (`0..=3`, `varseq_format`).
    pub varseq_format: u8,
    /// Modules preloaded at runtime startup (`pre_load`).
    pub pre_load: Vec<String>,
    /// Shared-object search directories (`library_path`).
    pub library_path: Vec<String>,
    /// Environment mutations applied via `setenv` / `unsetenv` (`None` = unset).
    pub env_overrides: BTreeMap<String, Option<String>>,
    /// Strongly-typed boolean runtime flags (`COB_CORE_ON_ERROR`, `COB_LS_NULLS`, `COB_BELL`, etc.).
    pub bool_flags: RuntimeBoolFlags,
    /// `COB_SORT_CHUNK` byte size (`sort_chunk`).
    pub sort_chunk_bytes: Option<u64>,
    /// `COB_SORT_MEMORY` byte size (`sort_memory`).
    pub sort_memory_bytes: Option<u64>,
    /// `COB_DUMP_WIDTH` column width (`dump_width`).
    pub dump_width: Option<u64>,
    /// `COB_FILE_PATH` directory override (`file_path`).
    pub file_path: Option<String>,
    /// `COB_TRACE_FILE` output path (`trace_file`).
    pub trace_file: Option<String>,
    /// `COB_TRACE_FORMAT` template string (`trace_format`).
    pub trace_format: Option<String>,
    /// `COB_CORE_FILENAME` output path (`core_filename`).
    pub core_filename: Option<String>,
    /// `COB_DUMP_FILE` output path (`dump_file`).
    pub dump_file: Option<String>,
    /// `COB_DISPLAY_PRINT_PIPE` command (`display_print_pipe`).
    pub display_print_pipe: Option<String>,
    /// `COB_DISPLAY_PRINT_FILE` output path (`display_print_file`).
    pub display_print_file: Option<String>,
    /// `COB_DISPLAY_PUNCH_FILE` output path (`display_punch_file`).
    pub display_punch_file: Option<String>,
}
