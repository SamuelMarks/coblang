//! Strongly-typed COBOL dialect policies and clean-room `.conf` configuration loader.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    CoblangError, CodepageId, Dialect, PointerByteWidth, Result, SourceFormat, StandardEra,
    TargetArch, TargetDataModel, TargetOsFamily,
};

/// Returns the host compile-time default [`TargetDataModel`] (`Llp64` on Windows, `Lp64` on Unix).
#[must_use]
const fn default_host_data_model() -> TargetDataModel {
    #[cfg(windows)]
    {
        TargetDataModel::Llp64
    }
    #[cfg(not(windows))]
    {
        TargetDataModel::Lp64
    }
}

/// Returns the host compile-time default [`TargetArch`].
#[must_use]
const fn default_host_target_arch() -> TargetArch {
    #[cfg(target_arch = "aarch64")]
    {
        TargetArch::Aarch64
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TargetArch::X86_64
    }
}

/// Returns the host compile-time default [`TargetOsFamily`].
#[must_use]
const fn default_host_target_os() -> TargetOsFamily {
    #[cfg(windows)]
    {
        TargetOsFamily::Windows
    }
    #[cfg(target_os = "macos")]
    {
        TargetOsFamily::MacOs
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        TargetOsFamily::Linux
    }
}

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

impl Default for InitialBoundsChecks {
    /// Returns all bounds checks disabled by default.
    fn default() -> Self {
        Self {
            subscript: BoundCheckToggle::Disabled,
            subscript_scope: SubscriptCheckScope::FullOdo,
            odo: BoundCheckToggle::Disabled,
            refmod: BoundCheckToggle::Disabled,
            ref_mod_zero_length: RefModZeroLengthPolicy::Forbidden,
        }
    }
}

impl InitialBoundsChecks {
    /// Applies a CLI `-fec=<spec>` or `-fno-ec=<spec>` exception selector.
    ///
    /// # Arguments
    ///
    /// * `toggle` - Target [`BoundCheckToggle`] state (`EnabledFatal` or `Disabled`).
    /// * `raw_spec` - Exception name selector (e.g. `"ALL"`, `"BOUND"`, `"EC-BOUND-SUBSCRIPT"`).
    pub fn apply_ec_cli_flag(&mut self, toggle: BoundCheckToggle, raw_spec: &str) {
        let lower = raw_spec.trim().to_ascii_lowercase();
        let norm = lower.strip_prefix("ec-").unwrap_or(&lower);
        match norm {
            "all" | "bound" => {
                self.subscript = toggle;
                self.odo = toggle;
                self.refmod = toggle;
            }
            "bound-subscript" => self.subscript = toggle,
            "bound-odo" => self.odo = toggle,
            "bound-ref-mod" => self.refmod = toggle,
            _ => {}
        }
    }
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

impl FeatureDisposition {
    /// Parses a `.conf` disposition value keyword.
    ///
    /// # Arguments
    ///
    /// * `val` - Trimmed lowercase configuration value string.
    #[must_use]
    pub fn parse_value(val: &str) -> Option<Self> {
        match val {
            "ok" | "yes" | "true" => Some(Self::Ok),
            "warning" => Some(Self::Warning),
            "archaic" => Some(Self::Archaic),
            "obsolete" => Some(Self::Obsolete),
            "skip" | "ignore" => Some(Self::Ignore),
            "error" | "no" | "false" => Some(Self::Error),
            "unconformable" => Some(Self::Unconformable),
            _ => None,
        }
    }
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

impl DpcInDataMode {
    /// Parses a case-insensitive `dpc-in-data` token (`"none"`, `"xml"`, `"json"`, `"all"`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed option value.
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        let lower = raw
            .trim()
            .trim_matches('"')
            .trim_matches(SQ)
            .to_ascii_lowercase();
        match lower.as_str() {
            "none" | "no" | "false" => Some(Self::None),
            "xml" => Some(Self::Xml),
            "json" => Some(Self::Json),
            "all" | "yes" | "true" => Some(Self::All),
            _ => None,
        }
    }

    /// Returns `true` if `XML GENERATE` should format decimal points with `,` under `DECIMAL-POINT IS COMMA`.
    #[must_use]
    pub const fn applies_to_xml(self) -> bool {
        matches!(self, Self::Xml | Self::All)
    }

    /// Returns `true` if `JSON GENERATE` should format decimal points with `,` under `DECIMAL-POINT IS COMMA`.
    #[must_use]
    pub const fn applies_to_json(self) -> bool {
        matches!(self, Self::Json | Self::All)
    }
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

impl ScreenSectionRules {
    /// Parses a case-insensitive `-fscreen-section-rules=` token.
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed option value.
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        let lower = raw
            .trim()
            .trim_matches('"')
            .trim_matches(SQ)
            .to_ascii_lowercase();
        match lower.as_str() {
            "gc" | "gnu" | "gnucobol" => Some(Self::Gc),
            "std" | "standard" | "iso" => Some(Self::Std),
            "acu" | "acucobol" => Some(Self::Acu),
            "mf" | "microfocus" => Some(Self::Mf),
            "rm" | "rmcobol" => Some(Self::Rm),
            "xopen" => Some(Self::Xopen),
            _ => None,
        }
    }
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
    /// Additional `.conf` feature dispositions keyed by canonical `.conf` option name.
    pub feature_rules: BTreeMap<String, FeatureDisposition>,
}

impl DialectConfig {
    /// Maps a built-in standard `.conf` filename (e.g. `"cobol2014.conf"`) to its [`Dialect`].
    ///
    /// # Arguments
    ///
    /// * `filename` - Basename or relative path passed to `-conf=` or `include`.
    #[must_use]
    pub fn builtin_from_conf_filename(filename: &str) -> Option<Dialect> {
        let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
        match base {
            "default.conf" | "lax.conf-inc" => Some(Dialect::Default),
            "cobol60.conf" | "cobol-60.conf" => Some(Dialect::Cobol60),
            "cobol61.conf" | "cobol-61.conf" => Some(Dialect::Cobol61),
            "cobol61ext.conf" | "cobol61-extended.conf" | "cobol-61-extended.conf" => {
                Some(Dialect::Cobol61Extended)
            }
            "cobol65.conf" | "cobol-65.conf" => Some(Dialect::Cobol65),
            "cobol68.conf" | "cobol-68.conf" => Some(Dialect::Cobol68),
            "cobol74.conf" | "cobol-74.conf" => Some(Dialect::Cobol74),
            "cobol85.conf" | "cobol-85.conf" => Some(Dialect::Cobol85),
            "cobol2002.conf" | "cobol-2002.conf" => Some(Dialect::Cobol2002),
            "cobol2014.conf" | "cobol-2014.conf" | "strict.conf" => Some(Dialect::Cobol2014),
            "cobol2023.conf" | "cobol-2023.conf" => Some(Dialect::Cobol2023),
            "gnu.conf" => Some(Dialect::Gnu),
            "ibm.conf" | "ibm-strict.conf" | "mvs.conf" | "mvs-strict.conf" => Some(Dialect::Ibm),
            "mf.conf" | "mf-strict.conf" | "rm.conf" | "rm-strict.conf" | "realia.conf"
            | "realia-strict.conf" | "gcos.conf" | "gcos-strict.conf" => Some(Dialect::MicroFocus),
            "bs2000.conf" | "bs2000-strict.conf" => Some(Dialect::Bs2000),
            "acu.conf" | "acu-strict.conf" => Some(Dialect::Acu),
            "xopen.conf" => Some(Dialect::XOpen),
            _ => None,
        }
    }

    /// Constructs the built-in [`DialectConfig`] preset for `dialect`.
    ///
    /// # Arguments
    ///
    /// * `dialect` - Target COBOL [`Dialect`] preset.
    #[must_use]
    pub fn for_dialect(dialect: Dialect) -> Self {
        let mut cfg = Self {
            base_dialect: dialect,
            profile_name: String::from(dialect.as_str()),
            tab_width: 8,
            tab_stops: Vec::new(),
            source_format_override: None,
            format_variant: SourceFormatVariant::Default,
            fold_copy: CopyFoldMode::Preserve,
            partial_replace_literal_src: PartialReplaceLiteralMode::SkipSameLength,
            pre_copybooks: Vec::new(),
            area_check: AreaCheckMode::Disabled,
            text_column: 72,
            max_word_length: 63,
            max_literal_length: 8191,
            max_pic_digits: 38,
            binary_byteorder: BinaryByteOrder::BigEndian,
            target_arch: default_host_target_arch(),
            target_os: default_host_target_os(),
            data_model: default_host_data_model(),
            pointer_width: default_host_data_model().pointer_byte_width(),
            binary_size: BinarySizePolicy::OneTwoFourEight,
            binary_truncate: TruncationMode::TruncateToPic,
            pretty_display: DisplayFormatMode::GnuPretty,
            display_sign: DisplaySignMode::Ascii,
            complex_odo: OdoComplexity::SimpleIsoOnly,
            odo_slide: OdoSlidePolicy::FixedMaxOffsets,
            default_colseq: DefaultColSeqMode::AsciiNative,
            default_file_colseq: DefaultColSeqMode::AsciiNative,
            internal_charset: crate::ebcdic_table::InternalCharsetMode::Ascii,
            ebcdic_tables: crate::ebcdic_table::EbcdicTranslationTables::default(),
            input_codepage: CodepageId::Utf8,
            exec_codepage: CodepageId::Utf8,
            exec_national_codepage: CodepageId::Utf16Be,
            bounds_checks: InitialBoundsChecks::default(),
            indirect_redefines: RedefinesChainPolicy::DirectOnly,
            larger_redefines: FeatureDisposition::Error,
            relaxed_syntax: RelaxedSyntaxMode::Strict,
            explicit_relax_syntax: ExplicitSyntaxRelaxation::DefaultStandard,
            constant_folding: ConstantFoldingMode::Enabled,
            sticky_linkage: StickyLinkageMode::Disabled,
            perform_style: PerformReturnStyle::IsoStack,
            assign_clause: AssignClauseDefault::Dynamic,
            default_byte: None,
            dpc_in_data: DpcInDataMode::None,
            xml_parse_mode: XmlParseMode::Xmlss,
            cli_intrinsics_mode: CliIntrinsicImportMode::None,
            bare_intrinsics_set: BTreeSet::new(),
            disabled_intrinsics: BTreeSet::new(),
            screen_section_rules: ScreenSectionRules::Gc,
            screen_conflict_policy: ScreenConflictPolicy::StrictError,
            custom_registers: BTreeSet::new(),
            disabled_registers: BTreeSet::new(),
            explicit_reserved_words: BTreeSet::new(),
            explicit_not_reserved_words: BTreeSet::new(),
            reserved_words: default_core_reserved_words(),
            feature_rules: BTreeMap::new(),
        };
        apply_dialect_overrides(&mut cfg, dialect);
        cfg
    }

    /// Returns `true` when `-fref-mod-group-bounds` enables group-extent reference-modification bounds on subordinate items.
    #[must_use]
    pub fn ref_mod_group_bounds(&self) -> bool {
        matches!(
            self.feature_rules.get("ref-mod-group-bounds"),
            Some(FeatureDisposition::Ok | FeatureDisposition::Warning)
        )
    }

    /// Updates `target_arch`, `target_os`, `data_model`, and `pointer_width` to match `triple`
    /// (`Ilp32` / `4`-byte pointers on `wasm32-*`, `Llp64` on `*-windows-*`, `Lp64` otherwise).
    ///
    /// # Arguments
    ///
    /// * `triple` - Target triple string (e.g. `"wasm32-wasip1"` or `"x86_64-pc-windows-msvc"`).
    pub fn apply_target_triple(&mut self, triple: &str) {
        self.target_arch = TargetArch::from_target_triple(triple);
        self.target_os = TargetOsFamily::from_target_triple(triple);
        self.data_model = TargetDataModel::from_target_triple(triple);
        self.pointer_width = self.data_model.pointer_byte_width();
    }

    /// Loads and applies a `.conf` configuration text buffer, resolving `include "..."` directives.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.conf` file text.
    /// * `path` - Logical or physical path of `text` (used for cycle detection and diagnostics).
    /// * `include_loader` - Callback returning the text of an `include "name"` target.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on syntax errors, unknown values, or `include` cycles.
    pub fn load_conf_text(
        &mut self,
        text: &str,
        path: &str,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let mut active_stack = BTreeSet::new();
        let mut saw_effective_rule = false;
        self.load_conf_inner(
            text,
            path,
            include_loader,
            &mut active_stack,
            &mut saw_effective_rule,
        )?;
        if !saw_effective_rule {
            return Err(CoblangError::ConfigLoad {
                path: String::from(path),
                line: 1,
                message: format!(
                    "configuration file `{path}` is incomplete (no configuration values defined)"
                ),
            });
        }
        Ok(())
    }

    /// Recursive `.conf` parser carrying `active_stack` to detect circular `include` directives.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.conf` text.
    /// * `path` - File identifier for `text`.
    /// * `include_loader` - Callback resolving included `.conf` files.
    /// * `active_stack` - Set of currently open `.conf` paths.
    /// * `saw_effective_rule` - Tracks whether at least one setting or `include` was processed.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on circular includes or malformed entries.
    fn load_conf_inner(
        &mut self,
        text: &str,
        path: &str,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
        active_stack: &mut BTreeSet<String>,
        saw_effective_rule: &mut bool,
    ) -> Result<()> {
        if !active_stack.insert(String::from(path)) {
            return Err(CoblangError::ConfigLoad {
                path: String::from(path),
                line: 1,
                message: format!("recursive configuration include of `{path}`"),
            });
        }

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = strip_conf_comment(raw_line).trim();
            if trimmed.is_empty() {
                continue;
            }
            if matches!(trimmed, "include" | "includeif") {
                return Err(CoblangError::ConfigLoad {
                    path: String::from(path),
                    line: line_no,
                    message: String::from("'include' without a value!"),
                });
            }
            let inc_parsed = if let Some(r) = trimmed
                .strip_prefix("includeif ")
                .or_else(|| trimmed.strip_prefix(INCLUDEIF_TAB))
            {
                Some((true, r.trim()))
            } else if let Some(r) = trimmed
                .strip_prefix("include ")
                .or_else(|| trimmed.strip_prefix(INCLUDE_TAB))
            {
                match r.trim_start().strip_prefix("if-exists") {
                    Some(after) => Some((true, after.trim())),
                    None => Some((false, r.trim())),
                }
            } else {
                None
            };
            if let Some((optional, raw_target)) = inc_parsed {
                let target = raw_target.trim_matches('"').trim_matches(SQ);
                if target.is_empty() {
                    return Err(CoblangError::ConfigLoad {
                        path: String::from(path),
                        line: line_no,
                        message: String::from("'include' without a value!"),
                    });
                }
                *saw_effective_rule = true;
                match include_loader(target) {
                    Ok(child_text) => {
                        if child_text.is_empty()
                            && let Some(builtin) = Self::builtin_from_conf_filename(target)
                        {
                            *self = Self::for_dialect(builtin);
                        }
                        self.load_conf_inner(
                            &child_text,
                            target,
                            include_loader,
                            active_stack,
                            saw_effective_rule,
                        )?;
                    }
                    Err(err) => {
                        if !optional {
                            return Err(err);
                        }
                    }
                }
                continue;
            }
            let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
                return Err(CoblangError::ConfigLoad {
                    path: String::from(path),
                    line: line_no,
                    message: format!("expected `key: value` entry, found `{trimmed}`"),
                });
            };
            let key_trimmed = raw_key.trim();
            if key_trimmed != "name" {
                *saw_effective_rule = true;
            }
            self.apply_conf_key_value(key_trimmed, raw_val.trim(), path, line_no)?;
        }

        active_stack.remove(path);
        Ok(())
    }

    /// Applies a single `key: value` configuration rule or `-cb_conf=key=value` CLI override.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `value` - Configuration value text.
    /// * `source_path` - File path or `"<cli>"` for error reporting.
    /// * `line` - 1-based line number inside `source_path`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if `key` has an invalid typed value.
    pub fn apply_conf_key_value(
        &mut self,
        key: &str,
        value: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        let lower_val = value
            .trim_matches('"')
            .trim_matches(SQ)
            .to_ascii_lowercase();
        match key {
            "name" => {
                self.profile_name = String::from(value.trim_matches('"').trim_matches(SQ));
                Ok(())
            }
            "tab-width" | "format" | "source-format" | "areacheck" | "text-column" => {
                self.apply_source_layout_key(key, &lower_val, value, source_path, line)
            }
            "word-length" => {
                let parsed = lower_val
                    .parse::<u16>()
                    .map_err(|_| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_word_length = parsed;
                Ok(())
            }
            "literal-length" => {
                let parsed = lower_val
                    .parse::<u32>()
                    .map_err(|_| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_literal_length = parsed;
                Ok(())
            }
            "pic-length" | "numeric-literal-length" => {
                let parsed = lower_val
                    .parse::<u8>()
                    .map_err(|_| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_pic_digits = parsed;
                Ok(())
            }
            "reserved" => {
                self.apply_reserved_words_spec(value);
                Ok(())
            }
            "not-reserved" => {
                self.apply_not_reserved_words_spec(value);
                Ok(())
            }
            "not-register" => {
                self.apply_not_register_cli_flag(value);
                Ok(())
            }
            _ => self.apply_policy_or_feature_key(key, &lower_val, value, source_path, line),
        }
    }

    /// Applies source-format and column/tab layout `.conf` keys (`tab-width`, `format`, `areacheck`, `text-column`).
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original raw value for diagnostics.
    /// * `source_path` - Source file path.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    fn apply_source_layout_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "tab-width" => {
                let mut stops = Vec::new();
                for (idx, part) in lower_val.split(',').enumerate() {
                    let parsed = part
                        .trim()
                        .parse::<u8>()
                        .map_err(|_| conf_err(source_path, line, key, raw_val))?;
                    if parsed == 0 || parsed > 64 {
                        return Err(conf_err(source_path, line, key, raw_val));
                    }
                    if idx == 0 {
                        self.tab_width = parsed;
                    }
                    stops.push(parsed);
                }
                self.tab_stops = if stops.len() > 1 { stops } else { Vec::new() };
            }
            "format" | "source-format" => match lower_val {
                "fixed" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Fixed;
                    self.text_column = 72;
                    self.area_check = AreaCheckMode::Disabled;
                }
                "cobol60" | "cobol61" | "cobol61ext" | "cobol65" | "cobol68" | "cobol74"
                | "cobol85" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Cobol85;
                    self.text_column = 72;
                }
                "variable" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Variable;
                    self.text_column = 250;
                }
                "xcard" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::XCard;
                    self.text_column = 255;
                }
                "crt" => {
                    self.source_format_override = Some(SourceFormat::Fixed);
                    self.format_variant = SourceFormatVariant::Crt;
                    self.text_column = 255;
                }
                "free" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = if self.base_dialect == Dialect::MicroFocus {
                        SourceFormatVariant::XOpen
                    } else {
                        SourceFormatVariant::IsoFree
                    };
                }
                "xopen" | "mf" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = SourceFormatVariant::XOpen;
                }
                "cobolx" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = SourceFormatVariant::CobolX;
                }
                "terminal" => {
                    self.source_format_override = Some(SourceFormat::Free);
                    self.format_variant = SourceFormatVariant::Terminal;
                }
                "auto" => {
                    self.source_format_override = Some(SourceFormat::Auto);
                    self.format_variant = SourceFormatVariant::Auto;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "areacheck" => match lower_val {
                "yes" | "true" | "warning" => self.area_check = AreaCheckMode::Warn,
                "error" => self.area_check = AreaCheckMode::Error,
                "no" | "false" | "disabled" => self.area_check = AreaCheckMode::Disabled,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                let parsed = lower_val
                    .parse::<u16>()
                    .map_err(|_| conf_err(source_path, line, key, raw_val))?;
                if parsed < 12 {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
                self.text_column = parsed;
            }
        }
        Ok(())
    }

    /// Applies strongly-typed enum keys (`binary-*`, `assign-clause`, etc.) or generic feature rules.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original raw value for diagnostics.
    /// * `source_path` - Source file path.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    fn apply_policy_or_feature_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "binary-byteorder" => match lower_val {
                "native" => self.binary_byteorder = BinaryByteOrder::Native,
                "big-endian" => self.binary_byteorder = BinaryByteOrder::BigEndian,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "binary-size" => match lower_val {
                "1-2-4-8" => self.binary_size = BinarySizePolicy::OneTwoFourEight,
                "2-4-8" => self.binary_size = BinarySizePolicy::TwoFourEight,
                "1--8" => self.binary_size = BinarySizePolicy::OneToEight,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "binary-truncate" => match lower_val {
                "yes" | "true" => self.binary_truncate = TruncationMode::TruncateToPic,
                "no" | "false" => self.binary_truncate = TruncationMode::NoTrunc,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "pretty-display" => match lower_val {
                "yes" | "true" => self.pretty_display = DisplayFormatMode::GnuPretty,
                "no" | "false" => self.pretty_display = DisplayFormatMode::GnuHardware,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "sign-ebcdic" | "display-sign" => match lower_val {
                "yes" | "true" | "ebcdic" => self.display_sign = DisplaySignMode::Ebcdic,
                "no" | "false" | "ascii" => self.display_sign = DisplaySignMode::Ascii,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "complex-odo" => match lower_val {
                "yes" | "true" => self.complex_odo = OdoComplexity::ComplexAllowed,
                "no" | "false" => self.complex_odo = OdoComplexity::SimpleIsoOnly,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "odoslide" => match lower_val {
                "yes" | "true" => {
                    self.odo_slide = OdoSlidePolicy::SlideVariablyLocated;
                    self.complex_odo = OdoComplexity::ComplexAllowed;
                }
                "no" | "false" => self.odo_slide = OdoSlidePolicy::FixedMaxOffsets,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "default-colseq" => match lower_val {
                "ebcdic" => self.default_colseq = DefaultColSeqMode::Ebcdic,
                "ascii" | "native" => self.default_colseq = DefaultColSeqMode::AsciiNative,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "default-file-colseq" => match lower_val {
                "ebcdic" => self.default_file_colseq = DefaultColSeqMode::Ebcdic,
                "ascii" | "native" => self.default_file_colseq = DefaultColSeqMode::AsciiNative,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "internal-ebcdic" => match lower_val {
                "yes" | "true" => {
                    self.internal_charset = crate::ebcdic_table::InternalCharsetMode::Ebcdic;
                    self.display_sign = DisplaySignMode::Ebcdic;
                }
                "no" | "false" => {
                    self.internal_charset = crate::ebcdic_table::InternalCharsetMode::Ascii;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "ebcdic-table" => {
                let tbl =
                    crate::ebcdic_table::EbcdicTranslationTables::from_builtin_name(lower_val)
                        .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                self.ebcdic_tables = tbl;
            }
            "indirect-redefines" => match lower_val {
                "yes" | "true" => self.indirect_redefines = RedefinesChainPolicy::IndirectAllowed,
                "no" | "false" => self.indirect_redefines = RedefinesChainPolicy::DirectOnly,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "larger-redefines" | "larger-redefines-ok" => {
                let disp = FeatureDisposition::parse_value(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                self.larger_redefines = disp;
            }
            "constant-folding" => match lower_val {
                "yes" | "true" => self.constant_folding = ConstantFoldingMode::Enabled,
                "no" | "false" => self.constant_folding = ConstantFoldingMode::Disabled,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "sticky-linkage" => match lower_val {
                "yes" | "true" => self.sticky_linkage = StickyLinkageMode::Sticky,
                "no" | "false" => self.sticky_linkage = StickyLinkageMode::Disabled,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "perform-osvs" => match lower_val {
                "yes" | "true" => self.perform_style = PerformReturnStyle::OsVsContinuation,
                "no" | "false" => self.perform_style = PerformReturnStyle::IsoStack,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                self.apply_ext_policy_or_feature_key(key, lower_val, raw_val, source_path, line)?;
            }
        }
        Ok(())
    }

    /// Applies XML/JSON, intrinsic, and generic feature-disposition `.conf` keys.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    fn apply_ext_policy_or_feature_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "relax-syntax-checks" | "relax-syntax" => {
                self.apply_relax_syntax_key(lower_val, raw_val, source_path, line, key)?;
            }
            "defaultbyte" => {
                self.default_byte =
                    parse_default_byte_value(raw_val, lower_val, source_path, line, key)?;
            }
            "assign-clause" => match lower_val {
                "dynamic" => self.assign_clause = AssignClauseDefault::Dynamic,
                "external" | "ibm" => self.assign_clause = AssignClauseDefault::External,
                "mf" => self.assign_clause = AssignClauseDefault::MicroFocus,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "dpc-in-data" => {
                self.dpc_in_data = DpcInDataMode::parse_token(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
            }
            "xml-parse-xmlss" => match lower_val {
                "yes" | "true" => self.xml_parse_mode = XmlParseMode::Xmlss,
                "no" | "false" => self.xml_parse_mode = XmlParseMode::Compat,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "intrinsics" => {
                self.apply_intrinsics_cli_flag(raw_val);
            }
            "not-intrinsic" => {
                self.apply_not_intrinsic_cli_flag(raw_val);
            }
            "intrinsic-function" => {
                let upper = raw_val
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ)
                    .to_ascii_uppercase();
                if !upper.is_empty() {
                    let _ = self.disabled_intrinsics.remove(&upper);
                }
            }
            "screen-section-rules" => {
                self.screen_section_rules = ScreenSectionRules::parse_token(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
            }
            "subscript-check" => match lower_val {
                "full" => {
                    self.bounds_checks.subscript_scope = SubscriptCheckScope::FullOdo;
                }
                "max" => {
                    self.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
                }
                "yes" | "true" => {
                    self.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
                    self.bounds_checks.subscript_scope = SubscriptCheckScope::FullOdo;
                }
                "no" | "false" | "off" => {
                    self.bounds_checks.subscript = BoundCheckToggle::Disabled;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "ref-mod-zero-length" => match lower_val {
                "yes" | "true" | "ok" | "warning" => {
                    self.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
                }
                "no" | "false" | "off" | "error" | "unconformable" => {
                    self.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Forbidden;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "ref-mod-group-bounds" => match lower_val {
                "yes" | "true" | "ok" | "warning" => {
                    let _ = self
                        .feature_rules
                        .insert(String::from("ref-mod-group-bounds"), FeatureDisposition::Ok);
                }
                "no" | "false" | "off" | "error" | "unconformable" => {
                    let _ = self.feature_rules.remove("ref-mod-group-bounds");
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                self.apply_copy_or_feature_rule_key(key, lower_val, raw_val, source_path, line)?;
            }
        }
        Ok(())
    }

    /// Applies `relax-syntax-checks` / `relax-syntax` boolean `.conf` directives.
    ///
    /// # Arguments
    ///
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    /// * `key` - Configuration key name.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if `lower_val` is not a boolean token.
    fn apply_relax_syntax_key(
        &mut self,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
        key: &str,
    ) -> Result<()> {
        match lower_val {
            "yes" | "true" => {
                self.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
                self.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
                self.screen_conflict_policy = ScreenConflictPolicy::RelaxedWarning;
                if self.area_check == AreaCheckMode::Error {
                    self.area_check = AreaCheckMode::Warn;
                }
                let _ = self
                    .feature_rules
                    .insert(String::from("redefines-with-value"), FeatureDisposition::Ok);
            }
            "no" | "false" => {
                self.relaxed_syntax = RelaxedSyntaxMode::Strict;
                self.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
                self.screen_conflict_policy = ScreenConflictPolicy::StrictError;
                self.area_check = match self.area_check {
                    AreaCheckMode::Disabled => AreaCheckMode::Warn,
                    AreaCheckMode::Warn | AreaCheckMode::Error => AreaCheckMode::Error,
                };
                if matches!(self.base_dialect, Dialect::Gnu | Dialect::MicroFocus) {
                    let _ = self
                        .feature_rules
                        .entry(String::from("control-division"))
                        .or_insert(FeatureDisposition::Ok);
                }
                let _ = self.feature_rules.remove("redefines-with-value");
            }
            _ => return Err(conf_err(source_path, line, key, raw_val)),
        }
        Ok(())
    }

    /// Applies preprocessor copy/replace keys and generic [`FeatureDisposition`] `.conf` rules.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the value is invalid for `key`.
    fn apply_copy_or_feature_rule_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "fold-copy" => match lower_val {
                "lower" => self.fold_copy = CopyFoldMode::Lower,
                "upper" => self.fold_copy = CopyFoldMode::Upper,
                "none" | "no" | "false" | "off" => self.fold_copy = CopyFoldMode::Preserve,
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "partial-replace-when-literal-src" => match lower_val {
                "skip" | "default" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::SkipSameLength;
                }
                "ok" | "yes" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::DefaultOk;
                }
                "error" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::Error;
                }
                "unconformable" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::Unconformable;
                }
                "warning" | "obsolete" | "archaic" => {
                    self.partial_replace_literal_src = PartialReplaceLiteralMode::Warning;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            "reserved-words" => {
                if !matches!(
                    lower_val,
                    "default"
                        | "cobol60"
                        | "cobol61"
                        | "cobol61ext"
                        | "cobol65"
                        | "cobol68"
                        | "cobol74"
                        | "cobol85"
                        | "cobol2002"
                        | "cobol2014"
                        | "cobol2023"
                        | "cobol"
                        | "gnu"
                        | "ibm"
                        | "mf"
                        | "bs2000"
                        | "acu"
                        | "rm"
                        | "mvs"
                        | "xopen"
                        | "gcos"
                        | "realia"
                        | "strict"
                        | "no"
                        | "off"
                ) {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "standard-define" => {
                let parsed = lower_val
                    .parse::<u8>()
                    .map_err(|_| conf_err(source_path, line, key, raw_val))?;
                if parsed > 12 {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "register" => {
                self.apply_register_cli_flag(raw_val);
            }
            "file-format" => match lower_val {
                "mf" => {
                    let _ = self.feature_rules.remove("__file-format-gc");
                    let _ = self
                        .feature_rules
                        .insert(String::from("__file-format-mf"), FeatureDisposition::Ok);
                }
                "gc" => {
                    let _ = self.feature_rules.remove("__file-format-mf");
                    let _ = self
                        .feature_rules
                        .insert(String::from("__file-format-gc"), FeatureDisposition::Ok);
                }
                "default" | "gnu" | "cobol" => {
                    let _ = self.feature_rules.remove("__file-format-mf");
                    let _ = self.feature_rules.remove("__file-format-gc");
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                return self.apply_system_or_feature_rule_key(
                    key,
                    lower_val,
                    raw_val,
                    source_path,
                    line,
                );
            }
        }
        Ok(())
    }

    /// Applies system/exception/charset keys and generic [`FeatureDisposition`] `.conf` rules.
    ///
    /// # Arguments
    ///
    /// * `key` - Configuration key name.
    /// * `lower_val` - Lowercased unquoted value.
    /// * `raw_val` - Original value text for diagnostics.
    /// * `source_path` - Origin path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if the key is unknown or `raw_val` is invalid.
    fn apply_system_or_feature_rule_key(
        &mut self,
        key: &str,
        lower_val: &str,
        raw_val: &str,
        source_path: &str,
        line: usize,
    ) -> Result<()> {
        match key {
            "system-name" => {
                for item in raw_val.split(',') {
                    let unescaped = item.replace("\\ ", " ");
                    let trimmed = unescaped.trim();
                    if !trimmed.is_empty() {
                        let _ = self
                            .explicit_reserved_words
                            .insert(trimmed.to_ascii_uppercase());
                    }
                }
            }
            "cobol-exceptions" => {
                if matches!(lower_val, "no" | "false" | "off") {
                    self.bounds_checks
                        .apply_ec_cli_flag(BoundCheckToggle::Disabled, "EC-ALL");
                } else {
                    self.bounds_checks
                        .apply_ec_cli_flag(BoundCheckToggle::EnabledFatal, raw_val);
                }
            }
            "input-charset" => {
                let cp = CodepageId::from_alias(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                self.input_codepage = cp;
            }
            "exec-charset" => {
                if let Some(cp) = CodepageId::from_alias(lower_val) {
                    self.exec_codepage = cp;
                } else if Self::is_supported_exec_charset_name(lower_val) {
                    self.exec_codepage = CodepageId::Ibm037;
                } else {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "exec-national-charset" => {
                if let Some(cp) = CodepageId::from_alias(lower_val) {
                    self.exec_national_codepage = cp;
                } else if Self::is_supported_exec_charset_name(lower_val) {
                    self.exec_national_codepage = CodepageId::Ibm037;
                } else {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "recursive-check" => match lower_val {
                "yes" | "true" | "on" | "1" => {
                    let _ = self.feature_rules.remove("__no-recursive-check");
                }
                "no" | "false" | "off" | "0" => {
                    let _ = self
                        .feature_rules
                        .insert(String::from("__no-recursive-check"), FeatureDisposition::Ok);
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                if !is_known_conf_feature_key(key) {
                    return Err(CoblangError::ConfigLoad {
                        path: String::from(source_path),
                        line,
                        message: format!("unknown configuration tag `{key}`"),
                    });
                }
                let disp = FeatureDisposition::parse_value(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                if matches!(key, "author-paragraph" | "comment-paragraphs") {
                    self.feature_rules
                        .insert(String::from("author-paragraph"), disp);
                    self.feature_rules
                        .insert(String::from("comment-paragraphs"), disp);
                } else {
                    self.feature_rules.insert(String::from(key), disp);
                }
            }
        }
        Ok(())
    }

    /// Returns `true` when `lower_val` names a recognized built-in EBCDIC translation table.
    ///
    /// # Arguments
    ///
    /// * `lower_val` - Lowercased unquoted charset name.
    #[must_use]
    fn is_supported_exec_charset_name(lower_val: &str) -> bool {
        crate::ebcdic_table::EbcdicTranslationTables::from_builtin_name(lower_val).is_some()
    }

    /// Applies `-fregister=name1,name2` (e.g. `LIN,COL`) onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated register specification.
    pub fn apply_register_cli_flag(&mut self, spec: &str) {
        for tok in spec.trim().trim_matches('"').trim_matches(SQ).split(',') {
            let up = tok
                .split('=')
                .next()
                .unwrap_or(tok)
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            if !up.is_empty() {
                let _ = self.disabled_registers.remove(&up);
                self.custom_registers.insert(up);
            }
        }
    }

    /// Applies `-fnot-register=name1,name2` onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated register specification.
    pub fn apply_not_register_cli_flag(&mut self, spec: &str) {
        for tok in spec.trim().trim_matches('"').trim_matches(SQ).split(',') {
            let up = tok
                .split('=')
                .next()
                .unwrap_or(tok)
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            if !up.is_empty() {
                let _ = self.custom_registers.remove(&up);
                self.disabled_registers.insert(up);
            }
        }
    }

    /// Applies `reserved:` / `-freserved=w1,w2` word specifications onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw single or comma-separated reserved word specification.
    pub fn apply_reserved_words_spec(&mut self, spec: &str) {
        for item in spec.split(',') {
            if let Some((lhs_raw, rhs_raw)) = item.split_once('=').or_else(|| item.split_once(':'))
            {
                let lhs_up = lhs_raw
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ)
                    .to_ascii_uppercase();
                let rhs_up = rhs_raw
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ)
                    .to_ascii_uppercase();
                let clean = lhs_up.trim_end_matches('*');
                if !clean.is_empty() && !rhs_up.is_empty() {
                    let _ = self.explicit_not_reserved_words.remove(clean);
                    if !lhs_up.ends_with('*') {
                        self.reserved_words.insert(String::from(clean));
                    }
                    self.explicit_reserved_words
                        .insert(format!("{lhs_up}={rhs_up}"));
                }
                continue;
            }
            let word = item
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            let clean = word.trim_end_matches('*');
            if !clean.is_empty() {
                let _ = self.explicit_not_reserved_words.remove(clean);
                if !word.ends_with('*') {
                    self.reserved_words.insert(String::from(clean));
                }
                self.explicit_reserved_words.insert(word);
            }
        }
    }

    /// Applies `not-reserved:` / `-fnot-reserved=w1,w2` word specifications onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw single or comma-separated word specification to unreserve.
    pub fn apply_not_reserved_words_spec(&mut self, spec: &str) {
        for item in spec.split(',') {
            let up = item
                .trim()
                .trim_matches('"')
                .trim_matches(SQ)
                .to_ascii_uppercase();
            let clean = up.trim_end_matches('*');
            if !clean.is_empty() {
                let _ = self.reserved_words.remove(clean);
                let _ = self.explicit_reserved_words.remove(clean);
                self.explicit_not_reserved_words.insert(String::from(clean));
            }
        }
    }

    /// Applies `-fintrinsics=ALL` or `-fintrinsics=name1,name2` onto `self`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated intrinsic specification.
    pub fn apply_intrinsics_cli_flag(&mut self, spec: &str) {
        let trimmed = spec.trim().trim_matches('"').trim_matches(SQ);
        if trimmed.eq_ignore_ascii_case("ALL") {
            self.cli_intrinsics_mode = CliIntrinsicImportMode::All;
            return;
        }
        if self.cli_intrinsics_mode == CliIntrinsicImportMode::None {
            self.cli_intrinsics_mode = CliIntrinsicImportMode::Listed;
        }
        for tok in trimmed.split(',') {
            let up = tok.trim().to_ascii_uppercase();
            if !up.is_empty() {
                let _ = self.disabled_intrinsics.remove(&up);
                self.bare_intrinsics_set.insert(up);
            }
        }
    }

    /// Applies `-fnot-intrinsic=name1,name2` onto `self`, disabling matching intrinsic names.
    ///
    /// # Arguments
    ///
    /// * `spec` - Raw comma-separated intrinsic names to disable.
    pub fn apply_not_intrinsic_cli_flag(&mut self, spec: &str) {
        for tok in spec.trim().trim_matches('"').trim_matches(SQ).split(',') {
            let up = tok.trim().to_ascii_uppercase();
            if !up.is_empty() {
                let _ = self.bare_intrinsics_set.remove(&up);
                self.disabled_intrinsics.insert(up);
            }
        }
    }

    /// Returns `true` when canonical uppercase `intrinsic_name` is active in this dialect configuration.
    ///
    /// # Arguments
    ///
    /// * `intrinsic_name` - Canonical uppercase intrinsic name (e.g. `"ABS"` or `"SUBSTITUTE"`).
    #[must_use]
    pub fn is_intrinsic_enabled(&self, intrinsic_name: &str) -> bool {
        if self.disabled_intrinsics.contains(intrinsic_name) {
            return false;
        }
        if self.base_dialect == Dialect::Acu && !is_acu_dialect_intrinsic(intrinsic_name) {
            return self.bare_intrinsics_set.contains(intrinsic_name);
        }
        true
    }

    /// Returns `true` when `intrinsic_name` was imported for bare (no-`FUNCTION`) calls via CLI/config.
    ///
    /// # Arguments
    ///
    /// * `intrinsic_name` - Canonical uppercase intrinsic name.
    #[must_use]
    pub fn is_bare_intrinsic_imported(&self, intrinsic_name: &str) -> bool {
        if !self.is_intrinsic_enabled(intrinsic_name) {
            return false;
        }
        match self.cli_intrinsics_mode {
            CliIntrinsicImportMode::None => false,
            CliIntrinsicImportMode::All => true,
            CliIntrinsicImportMode::Listed => self.bare_intrinsics_set.contains(intrinsic_name),
        }
    }
}

/// Returns `true` when `name` belongs to the ACUCOBOL-GT (`-std=acu`) intrinsic set.
///
/// # Arguments
///
/// * `name` - Canonical uppercase intrinsic name.
#[must_use]
fn is_acu_dialect_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "ABS"
            | "ACOS"
            | "ANNUITY"
            | "ASIN"
            | "ATAN"
            | "CHAR"
            | "COS"
            | "CURRENT-DATE"
            | "DATE-OF-INTEGER"
            | "DAY-OF-INTEGER"
            | "FACTORIAL"
            | "INTEGER"
            | "INTEGER-OF-DATE"
            | "INTEGER-OF-DAY"
            | "INTEGER-PART"
            | "LENGTH"
            | "LOG"
            | "LOG10"
            | "LOWER-CASE"
            | "MAX"
            | "MEAN"
            | "MEDIAN"
            | "MIDRANGE"
            | "MIN"
            | "MOD"
            | "NUMVAL"
            | "NUMVAL-C"
            | "ORD"
            | "ORD-MAX"
            | "ORD-MIN"
            | "PRESENT-VALUE"
            | "RANDOM"
            | "RANGE"
            | "REM"
            | "REVERSE"
            | "SIN"
            | "SQRT"
            | "STANDARD-DEVIATION"
            | "SUM"
            | "TAN"
            | "UPPER-CASE"
            | "VARIANCE"
            | "WHEN-COMPILED"
    )
}

/// Valid compiler `.conf` feature/boolean disposition tags accepted by [`DialectConfig`].
const KNOWN_CONF_FEATURE_KEYS: &[&str] = &[
    "accept-auto",
    "accept-display-extensions",
    "accept-update",
    "acu-literals",
    "acucobol-literals",
    "acucomment",
    "align-opt",
    "align-record",
    "allocate-statement",
    "alter-statement",
    "arithmetic-osvs",
    "assign-disk-from",
    "assign-ext-dyn",
    "assign-using-variable",
    "assign-variable",
    "author-paragraph",
    "binary-comp-1",
    "binary-sync-clause",
    "call-convention-linkage",
    "call-convention-mnemonic",
    "call-overflow",
    "call-statement",
    "comment-paragraphs",
    "console-is-crt",
    "constant-01",
    "constant-78",
    "constant-section",
    "continue-after",
    "control-division",
    "copy-statement",
    "data-records-clause",
    "debugging-line",
    "debugging-mode",
    "define-constant-directive",
    "depending-on-not-fixed",
    "device-mnemonics",
    "display-special-fig-consts",
    "ebcdic-symbolic-characters",
    "ec-exception",
    "eject-statement",
    "entry-statement",
    "evaluate-statement",
    "examine-statement",
    "filename-mapping",
    "float-decimal-usage",
    "free-format",
    "free-redefines-position",
    "function-id",
    "goto-entry",
    "goto-statement-without-name",
    "hexadecimal-boolean",
    "hexadecimal-national-literals",
    "hexadecimal-utf8-literals",
    "hostsign",
    "hp-octal-literals",
    "implicit-assign-dynamic-var",
    "incorrect-conf-sec-order",
    "indexed-by-clause",
    "indexed-organization",
    "init-justify",
    "initialize-statement",
    "inspect-statement",
    "json-statement",
    "keycompress",
    "label-records-clause",
    "length-in-data-division",
    "line-col-zero-default",
    "listing-statements",
    "local-implies-recursive",
    "memory-size-clause",
    "merge-statement",
    "mfcomment",
    "missing-period",
    "missing-statement",
    "move-figurative-constant-to-numeric",
    "move-figurative-quote-to-numeric",
    "move-figurative-space-to-numeric",
    "move-ibm",
    "move-non-numeric-lit-to-numeric-is-zero",
    "move-noninteger-to-alphanumeric",
    "multiple-file-tape-clause",
    "national-character-literals",
    "national-literals",
    "national-usage",
    "next-sentence-phrase",
    "no-echo-means-secure",
    "nonnumeric-with-numeric-group-usage",
    "not-exception-before-exception",
    "note-statement",
    "numeric-boolean",
    "numeric-pointer",
    "numeric-value-for-edited-item",
    "occurs-max-length-without-subscript",
    "odo-last-varlen",
    "odo-without-to",
    "oo-cobol",
    "padding-character-clause",
    "perform-varying-without-by",
    "picture-l",
    "program-name-redefinition",
    "program-prototypes",
    "record-contains-depending-clause",
    "record-delim-with-fixed-recs",
    "record-delimiter",
    "record-sequential-advancing",
    "records-mismatch-record-clause",
    "redefines-with-value",
    "reference-bounds-check",
    "reference-modification",
    "reference-out-of-declaratives",
    "relax-level-hierarchy",
    "renames-clause",
    "renames-uncommon-levels",
    "replace-statement",
    "report-column-plus",
    "report-writer",
    "same-as-clause",
    "scope-terminators",
    "search-statement",
    "section-segments",
    "self-call-recursive",
    "sequential-delimiters",
    "sort-statement",
    "special-names-clause",
    "stop-error-statement",
    "stop-identifier",
    "stop-identifier-statement",
    "stop-literal",
    "stop-literal-statement",
    "string-statement",
    "symbolic-constant",
    "sync-left-right",
    "synchronized-clause",
    "title-statement",
    "top-level-occurs-clause",
    "transaction-statement",
    "type-to-clause",
    "unstring-statement",
    "usage-type",
    "use-for-debugging",
    "utf8-literals",
    "utf8-usage",
    "validate-statement",
    "value-of-clause",
    "vsam-status",
    "word-continuation",
    "xml-generate-extra-phrases",
    "zero-length-literals",
];

/// Checks whether `key` is a valid compiler `.conf` feature/boolean disposition tag.
///
/// # Arguments
///
/// * `key` - Lowercase configuration tag name.
#[must_use]
fn is_known_conf_feature_key(key: &str) -> bool {
    KNOWN_CONF_FEATURE_KEYS.contains(&key)
}

/// Populates default preprocessor feature dispositions (`word-continuation`, `define-constant-directive`).
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
/// * `dialect` - Requested [`Dialect`].
fn apply_preprocessor_feature_defaults(cfg: &mut DialectConfig, dialect: Dialect) {
    let (word_cont, def_const) = match dialect {
        Dialect::Cobol2014 | Dialect::Cobol2023 => (
            FeatureDisposition::Archaic,
            FeatureDisposition::Unconformable,
        ),
        Dialect::Gnu | Dialect::Default => {
            (FeatureDisposition::Warning, FeatureDisposition::Archaic)
        }
        Dialect::MicroFocus => (FeatureDisposition::Ok, FeatureDisposition::Ok),
        Dialect::Cobol60
        | Dialect::Cobol61
        | Dialect::Cobol61Extended
        | Dialect::Cobol65
        | Dialect::Cobol68
        | Dialect::Cobol74
        | Dialect::Cobol85
        | Dialect::Cobol2002
        | Dialect::Ibm
        | Dialect::Bs2000
        | Dialect::Acu
        | Dialect::XOpen => (FeatureDisposition::Ok, FeatureDisposition::Unconformable),
    };
    cfg.feature_rules
        .insert(String::from("word-continuation"), word_cont);
    cfg.feature_rules
        .insert(String::from("define-constant-directive"), def_const);
}

/// Declarative chronological standard capability profile across all 10 formal COBOL standards (`1960`–`2023`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardEraProfile {
    /// Active chronological [`StandardEra`].
    pub era: StandardEra,
    /// Default fixed-format Area A / Area B placement diagnostic mode.
    pub area_check: AreaCheckMode,
    /// Maximum user-defined word length (`30` in `1960`–`1985`, `63` in `2002`–`2023`).
    pub max_word_length: u16,
    /// Maximum alphanumeric literal byte length (`120` in `1960`–`1974`, `160` in `1985`, `8191` in `2002`–`2023`).
    pub max_literal_length: u32,
    /// Maximum numeric `PICTURE` digit count (`18` in `1960`–`1985`, `38` in `2002`–`2023`).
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
    /// `COPY` library inclusion disposition (`Ok` from `COBOL-68` onward).
    pub copy_statement: FeatureDisposition,
    /// Inter-program `CALL` disposition (`Ok` from `COBOL-68` onward).
    pub call_statement: FeatureDisposition,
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
    /// `IS TYPEDEF` / `USAGE type-name` strong type disposition (`Ok` from `COBOL-2002` onward).
    pub usage_type: FeatureDisposition,
    /// IEEE 754-2008 `FLOAT-DECIMAL-16` / `FLOAT-DECIMAL-34` disposition (`Ok` from `COBOL-2014` onward).
    pub float_decimal_usage: FeatureDisposition,
    /// `VALIDATE` verb disposition (`Ok` from `COBOL-2014` onward).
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

impl StandardEraProfile {
    /// Computes the exhaustive [`StandardEraProfile`] for `era` using chronological ordering on [`StandardEra`].
    ///
    /// # Arguments
    ///
    /// * `era` - Target formal standard era (`Cobol60`..=`Cobol2023`).
    #[must_use]
    pub fn for_era(era: StandardEra) -> Self {
        let gate = |ok: bool| {
            if ok {
                FeatureDisposition::Ok
            } else {
                FeatureDisposition::Unconformable
            }
        };
        let is_modern_2002 = era >= StandardEra::Cobol2002;
        Self {
            era,
            area_check: if is_modern_2002 {
                AreaCheckMode::Disabled
            } else {
                AreaCheckMode::Error
            },
            max_word_length: if is_modern_2002 { 63 } else { 30 },
            max_literal_length: if is_modern_2002 {
                8191
            } else if era == StandardEra::Cobol85 {
                160
            } else {
                120
            },
            max_pic_digits: if is_modern_2002 { 38 } else { 18 },
            larger_redefines: if is_modern_2002 {
                FeatureDisposition::Error
            } else {
                FeatureDisposition::Unconformable
            },
            screen_section_rules: if is_modern_2002 {
                ScreenSectionRules::Std
            } else {
                ScreenSectionRules::Gc
            },
            constant_section: gate(era <= StandardEra::Cobol65),
            note_statement: gate(era <= StandardEra::Cobol68),
            examine_statement: if era <= StandardEra::Cobol68 {
                FeatureDisposition::Ok
            } else if era == StandardEra::Cobol74 {
                FeatureDisposition::Obsolete
            } else {
                FeatureDisposition::Unconformable
            },
            renames_clause: gate(era >= StandardEra::Cobol61),
            sort_statement: gate(era >= StandardEra::Cobol61Extended),
            report_writer: gate(era >= StandardEra::Cobol61Extended),
            indexed_by_clause: gate(era >= StandardEra::Cobol65),
            search_statement: gate(era >= StandardEra::Cobol65),
            copy_statement: gate(era >= StandardEra::Cobol68),
            call_statement: gate(era >= StandardEra::Cobol68),
            inspect_statement: gate(era >= StandardEra::Cobol74),
            string_statement: gate(era >= StandardEra::Cobol74),
            unstring_statement: gate(era >= StandardEra::Cobol74),
            merge_statement: gate(era >= StandardEra::Cobol74),
            indexed_organization: gate(era >= StandardEra::Cobol74),
            scope_terminators: gate(era >= StandardEra::Cobol85),
            evaluate_statement: gate(era >= StandardEra::Cobol85),
            initialize_statement: gate(era >= StandardEra::Cobol85),
            reference_modification: gate(era >= StandardEra::Cobol85),
            replace_statement: gate(era >= StandardEra::Cobol85),
            free_format: gate(is_modern_2002),
            oo_cobol: gate(is_modern_2002),
            national_usage: gate(is_modern_2002),
            allocate_statement: gate(is_modern_2002),
            ec_exception: gate(is_modern_2002),
            function_id: gate(is_modern_2002),
            usage_type: gate(is_modern_2002),
            float_decimal_usage: gate(era >= StandardEra::Cobol2014),
            validate_statement: gate(era >= StandardEra::Cobol2014),
            utf8_usage: gate(era >= StandardEra::Cobol2023),
            utf8_literals: gate(era >= StandardEra::Cobol2023),
            json_statement: gate(era >= StandardEra::Cobol2023),
            continue_after: gate(era >= StandardEra::Cobol2023),
            transaction_statement: gate(era >= StandardEra::Cobol2023),
        }
    }

    /// Applies this [`StandardEraProfile`] onto `cfg`, populating limits, format rules, and `feature_rules`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`DialectConfig`] updated in place.
    pub fn apply_to_config(&self, cfg: &mut DialectConfig) {
        cfg.area_check = self.area_check;
        cfg.max_word_length = self.max_word_length;
        cfg.max_literal_length = self.max_literal_length;
        cfg.max_pic_digits = self.max_pic_digits;
        cfg.pretty_display = DisplayFormatMode::IsoStandard;
        cfg.larger_redefines = self.larger_redefines;
        cfg.screen_section_rules = self.screen_section_rules;
        let _ = cfg
            .feature_rules
            .insert(String::from("constant-section"), self.constant_section);
        if self.era >= StandardEra::Cobol2002 {
            let _ = cfg.disabled_registers.insert(String::from("WHEN-COMPILED"));
            if self.era == StandardEra::Cobol2002 {
                let _ = cfg.explicit_reserved_words.insert(String::from("TERMINAL"));
                let _ = cfg.explicit_reserved_words.insert(String::from("SEND"));
            }
            if self.era < StandardEra::Cobol2023 {
                let _ = cfg
                    .feature_rules
                    .insert(String::from("utf8-literals"), self.utf8_literals);
                let _ = cfg.feature_rules.insert(
                    String::from("hexadecimal-utf8-literals"),
                    self.utf8_literals,
                );
            }
        }
        if self.era <= StandardEra::Cobol74 {
            for (key, disp) in [
                ("comment-paragraphs", FeatureDisposition::Ok),
                ("alter-statement", FeatureDisposition::Ok),
                ("goto-statement-without-name", FeatureDisposition::Ok),
                ("stop-literal-statement", FeatureDisposition::Ok),
                ("memory-size-clause", FeatureDisposition::Ok),
                ("note-statement", self.note_statement),
                ("examine-statement", self.examine_statement),
                ("sort-statement", self.sort_statement),
                ("report-writer", self.report_writer),
                ("search-statement", self.search_statement),
                ("inspect-statement", self.inspect_statement),
                ("string-statement", self.string_statement),
                ("unstring-statement", self.unstring_statement),
                ("merge-statement", self.merge_statement),
                ("evaluate-statement", self.evaluate_statement),
                ("initialize-statement", self.initialize_statement),
                ("oo-cobol", self.oo_cobol),
                ("usage-type", self.usage_type),
            ] {
                let _ = cfg.feature_rules.insert(String::from(key), disp);
            }
        } else if self.era == StandardEra::Cobol85 {
            let _ = cfg
                .feature_rules
                .insert(String::from("note-statement"), self.note_statement);
            let _ = cfg
                .feature_rules
                .insert(String::from("examine-statement"), self.examine_statement);
        }
        for (key, disp) in [
            ("renames-clause", self.renames_clause),
            ("indexed-by-clause", self.indexed_by_clause),
            ("copy-statement", self.copy_statement),
            ("call-statement", self.call_statement),
            ("indexed-organization", self.indexed_organization),
            ("scope-terminators", self.scope_terminators),
            ("reference-modification", self.reference_modification),
            ("replace-statement", self.replace_statement),
            ("free-format", self.free_format),
            ("national-usage", self.national_usage),
            ("allocate-statement", self.allocate_statement),
            ("ec-exception", self.ec_exception),
            ("function-id", self.function_id),
            ("float-decimal-usage", self.float_decimal_usage),
            ("validate-statement", self.validate_statement),
            ("utf8-usage", self.utf8_usage),
            ("json-statement", self.json_statement),
            ("continue-after", self.continue_after),
            ("transaction-statement", self.transaction_statement),
        ] {
            let _ = cfg.feature_rules.insert(String::from(key), disp);
        }
    }
}

/// Applies IBM Enterprise COBOL preset overrides to `cfg`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
fn apply_ibm_dialect_overrides(cfg: &mut DialectConfig) {
    cfg.max_word_length = 30;
    cfg.area_check = AreaCheckMode::Warn;
    cfg.binary_size = BinarySizePolicy::TwoFourEight;
    cfg.display_sign = DisplaySignMode::Ebcdic;
    cfg.complex_odo = OdoComplexity::ComplexAllowed;
    cfg.odo_slide = OdoSlidePolicy::SlideVariablyLocated;
    cfg.indirect_redefines = RedefinesChainPolicy::IndirectAllowed;
    cfg.larger_redefines = FeatureDisposition::Warning;
    cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    cfg.sticky_linkage = StickyLinkageMode::Sticky;
    cfg.perform_style = PerformReturnStyle::OsVsContinuation;
    cfg.assign_clause = AssignClauseDefault::External;
    cfg.pretty_display = DisplayFormatMode::GnuHardware;
}

/// Applies Micro Focus COBOL preset overrides to `cfg`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
fn apply_mf_dialect_overrides(cfg: &mut DialectConfig) {
    cfg.binary_size = BinarySizePolicy::OneToEight;
    cfg.binary_truncate = TruncationMode::NoTrunc;
    cfg.complex_odo = OdoComplexity::ComplexAllowed;
    cfg.indirect_redefines = RedefinesChainPolicy::IndirectAllowed;
    cfg.larger_redefines = FeatureDisposition::Ok;
    cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
    cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    cfg.assign_clause = AssignClauseDefault::MicroFocus;
    cfg.screen_section_rules = ScreenSectionRules::Mf;
    let _ = cfg.feature_rules.insert(
        String::from("move-noninteger-to-alphanumeric"),
        FeatureDisposition::Warning,
    );
}

/// Applies preset differences for each [`Dialect`] variant.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] initialized with ISO/default values.
/// * `dialect` - Requested [`Dialect`].
fn apply_dialect_overrides(cfg: &mut DialectConfig, dialect: Dialect) {
    apply_preprocessor_feature_defaults(cfg, dialect);
    if let Some(era) = dialect.standard_era() {
        StandardEraProfile::for_era(era).apply_to_config(cfg);
        return;
    }
    match dialect {
        Dialect::Gnu | Dialect::Default => {
            cfg.complex_odo = if dialect == Dialect::Gnu {
                OdoComplexity::SimpleIsoOnly
            } else {
                OdoComplexity::ComplexAllowed
            };
            cfg.indirect_redefines = RedefinesChainPolicy::DirectOnly;
            cfg.larger_redefines = FeatureDisposition::Error;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
        }
        Dialect::Ibm => apply_ibm_dialect_overrides(cfg),
        Dialect::MicroFocus => apply_mf_dialect_overrides(cfg),
        Dialect::Bs2000 => {
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        }
        Dialect::Acu => {
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
            cfg.screen_section_rules = ScreenSectionRules::Acu;
            cfg.default_byte = Some(b' ');
        }
        Dialect::XOpen
        | Dialect::Cobol60
        | Dialect::Cobol61
        | Dialect::Cobol61Extended
        | Dialect::Cobol65
        | Dialect::Cobol68
        | Dialect::Cobol74
        | Dialect::Cobol85
        | Dialect::Cobol2002
        | Dialect::Cobol2014
        | Dialect::Cobol2023 => {
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
            cfg.screen_section_rules = ScreenSectionRules::Xopen;
        }
    }
}

/// Strips `#` comments outside double/single quotes from a `.conf` line.
///
/// # Arguments
///
/// * `line` - Raw `.conf` line.
#[must_use]
fn strip_conf_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        if ch == '"' || ch == SQ {
            in_quotes = !in_quotes;
        } else if ch == '#' && !in_quotes {
            return line.get(..idx).unwrap_or(line);
        }
    }
    line
}

/// Builds a [`CoblangError::ConfigLoad`] error for an invalid `key: value` pair.
///
/// # Arguments
///
/// * `path` - Configuration file path.
/// * `line` - 1-based line number.
/// * `key` - Option key.
/// * `val` - Rejected option value.
#[must_use]
fn conf_err(path: &str, line: usize, key: &str, val: &str) -> CoblangError {
    CoblangError::ConfigLoad {
        path: String::from(path),
        line,
        message: format!("invalid value `{val}` for configuration key `{key}`"),
    }
}

/// Baseline uppercase COBOL reserved words shared across dialects.
const CORE_RESERVED_WORDS: &[&str] = &[
    "ACCEPT",
    "ADD",
    "ALLOCATE",
    "ALTER",
    "CALL",
    "CANCEL",
    "CLOSE",
    "COMPUTE",
    "CONFIGURATION",
    "CONTINUE",
    "COPY",
    "DATA",
    "DECLARATIVES",
    "DELETE",
    "DISPLAY",
    "DIVIDE",
    "DIVISION",
    "ELSE",
    "END",
    "END-CALL",
    "END-COMPUTE",
    "END-EVALUATE",
    "END-IF",
    "END-PERFORM",
    "END-READ",
    "END-SEARCH",
    "END-STRING",
    "END-UNSTRING",
    "END-WRITE",
    "ENVIRONMENT",
    "EVALUATE",
    "EXIT",
    "FD",
    "FILE",
    "FILE-CONTROL",
    "FILLER",
    "FREE",
    "FUNCTION",
    "FUNCTION-ID",
    "GENERATE",
    "GIVING",
    "GO",
    "GOBACK",
    "IDENTIFICATION",
    "IF",
    "INITIALIZE",
    "INITIATE",
    "INPUT-OUTPUT",
    "INSPECT",
    "INVOKE",
    "LINKAGE",
    "LOCAL-STORAGE",
    "MERGE",
    "MESSAGE",
    "MOVE",
    "MULTIPLY",
    "NEXT",
    "OCCURS",
    "OPEN",
    "PERFORM",
    "PIC",
    "PICTURE",
    "PROCEDURE",
    "PROGRAM-ID",
    "RAISE",
    "READ",
    "REDEFINES",
    "RELEASE",
    "RENAMES",
    "REPLACE",
    "REPORT",
    "RESUME",
    "RETURN",
    "RETURNING",
    "REWRITE",
    "RD",
    "SCREEN",
    "SD",
    "SEARCH",
    "SECTION",
    "SELECT",
    "SET",
    "SORT",
    "SPECIAL-NAMES",
    "START",
    "STOP",
    "STRING",
    "SUBTRACT",
    "SUPPRESS",
    "TERMINATE",
    "THEN",
    "TO",
    "UNLOCK",
    "UNSTRING",
    "USAGE",
    "USING",
    "VALUE",
    "WHEN",
    "WORKING-STORAGE",
    "WRITE",
];

/// Parses a `defaultbyte` / `-fdefaultbyte` value (`none`, `0..=255`, `0x00..=0xFF`, or single ASCII character).
///
/// # Arguments
///
/// * `raw_val` - Trimmed raw configuration value (preserving case and optional quotes).
/// * `lower_val` - Unquoted lowercase configuration value.
/// * `source_path` - Configuration file path for diagnostics.
/// * `line` - 1-based line number for diagnostics.
/// * `key` - Configuration key name for diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::ConfigLoad`] if `raw_val` is not a valid `defaultbyte` specification.
fn parse_default_byte_value(
    raw_val: &str,
    lower_val: &str,
    source_path: &str,
    line: usize,
    key: &str,
) -> Result<Option<u8>> {
    let trimmed = raw_val.trim();
    if let Some(unquoted) = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix(SQ).and_then(|s| s.strip_suffix(SQ)))
    {
        if let [single] = unquoted.as_bytes() {
            return Ok(Some(*single));
        }
        return Err(conf_err(source_path, line, key, raw_val));
    }
    match lower_val {
        "none" | "init" => return Ok(None),
        "space" | "spaces" => return Ok(Some(b' ')),
        "zero" | "zeros" | "zeroes" | "low-value" | "low-values" => return Ok(Some(0)),
        "high-value" | "high-values" => return Ok(Some(0xFF)),
        "quote" | "quotes" => return Ok(Some(b'"')),
        _ => {}
    }
    if let Some(hex_str) = lower_val.strip_prefix("0x") {
        let byte = u8::from_str_radix(hex_str, 16)
            .map_err(|_| conf_err(source_path, line, key, raw_val))?;
        return Ok(Some(byte));
    }
    if let Ok(num) = trimmed.parse::<u8>() {
        return Ok(Some(num));
    }
    if let [single] = trimmed.as_bytes() {
        return Ok(Some(*single));
    }
    Err(conf_err(source_path, line, key, raw_val))
}

/// Returns the core uppercase COBOL reserved-word baseline shared across dialects.
#[must_use]
fn default_core_reserved_words() -> BTreeSet<String> {
    CORE_RESERVED_WORDS
        .iter()
        .copied()
        .map(String::from)
        .collect()
}

impl DialectConfig {
    /// Returns `true` when `word_upper` (already uppercase) is a standard or vendor reserved word in at least one dialect.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase identifier token.
    #[must_use]
    pub fn is_reserved_in_any_dialect(word_upper: &str) -> bool {
        CORE_RESERVED_WORDS.contains(&word_upper)
            || matches!(
                word_upper,
                "ALLOCATE"
                    | "BASED"
                    | "CD"
                    | "COMMUNICATION"
                    | "CONVERSION"
                    | "CYCLE"
                    | "DESTROY"
                    | "DISABLE"
                    | "ENABLE"
                    | "ENTRY"
                    | "EXAMINE"
                    | "EXHIBIT"
                    | "FREE"
                    | "GOBACK"
                    | "HANDLE"
                    | "INQUIRE"
                    | "MODIFY"
                    | "PARAGRAPH"
                    | "PURGE"
                    | "READY"
                    | "RECEIVE"
                    | "REFERENCES"
                    | "REPORT"
                    | "REPORTS"
                    | "RESET"
                    | "RETURNING"
                    | "SCREEN"
                    | "SEND"
                    | "THREAD"
                    | "TRACE"
                    | "TRANSFORM"
                    | "TYPEDEF"
            )
    }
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
    /// Validated boolean runtime flags keyed by normalized lowercase tag.
    pub bool_flags: BTreeMap<String, bool>,
    /// Validated byte-size / integer runtime parameters keyed by normalized lowercase tag.
    pub numeric_params: BTreeMap<String, u64>,
    /// Validated string/path runtime parameters keyed by normalized lowercase tag.
    pub string_params: BTreeMap<String, String>,
}

impl RuntimeConfig {
    /// Parses and validates a runtime `.cfg` text document, expanding `${VAR:-default}` references
    /// and recursive `include` / `includeif` directives.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.cfg` file text.
    /// * `path` - Logical or physical `.cfg` file path for diagnostics and cycle checks.
    /// * `env_lookup` - Callback resolving ambient environment variable values.
    /// * `include_loader` - Callback loading nested `.cfg` files.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on unknown keys, invalid values, bare `include`,
    /// missing required includes, or recursive include loops.
    pub fn load_cfg_text(
        &mut self,
        text: &str,
        path: &str,
        env_lookup: &dyn Fn(&str) -> Option<String>,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let mut active_stack = BTreeSet::new();
        self.load_cfg_inner(text, path, env_lookup, include_loader, &mut active_stack)
    }

    /// Recursive `.cfg` loader tracking `active_stack` to reject circular includes.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.cfg` file text.
    /// * `path` - Active file path.
    /// * `env_lookup` - Environment variable lookup function.
    /// * `include_loader` - Include file loader callback.
    /// * `active_stack` - Currently open `.cfg` file paths.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on syntax, key/value, or include errors.
    fn load_cfg_inner(
        &mut self,
        text: &str,
        path: &str,
        env_lookup: &dyn Fn(&str) -> Option<String>,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
        active_stack: &mut BTreeSet<String>,
    ) -> Result<()> {
        if !active_stack.insert(String::from(path)) {
            return Err(CoblangError::ConfigLoad {
                path: String::from(path),
                line: 1,
                message: format!("recursive configuration include of `{path}`"),
            });
        }

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = strip_conf_comment(raw_line).trim();
            if trimmed.is_empty() {
                continue;
            }
            if matches!(trimmed, "include" | "includeif") {
                return Err(CoblangError::ConfigLoad {
                    path: String::from(path),
                    line: line_no,
                    message: String::from("'include' without a value!"),
                });
            }
            let inc_parsed = if let Some(r) = trimmed
                .strip_prefix("includeif ")
                .or_else(|| trimmed.strip_prefix(INCLUDEIF_TAB))
            {
                Some((true, r.trim()))
            } else {
                trimmed
                    .strip_prefix("include ")
                    .or_else(|| trimmed.strip_prefix(INCLUDE_TAB))
                    .map(|r| (false, r.trim()))
            };
            if let Some((optional, raw_target)) = inc_parsed {
                let unquoted = raw_target.trim_matches('"').trim_matches(SQ);
                let expanded = expand_cfg_env_vars(unquoted, env_lookup, &self.env_overrides);
                if expanded.is_empty() {
                    return Err(CoblangError::ConfigLoad {
                        path: String::from(path),
                        line: line_no,
                        message: String::from("'include' without a value!"),
                    });
                }
                match include_loader(&expanded) {
                    Ok(child_text) => {
                        self.load_cfg_inner(
                            &child_text,
                            &expanded,
                            env_lookup,
                            include_loader,
                            active_stack,
                        )?;
                    }
                    Err(err) => {
                        if !optional {
                            return Err(err);
                        }
                    }
                }
                continue;
            }
            let (raw_key, raw_val) = split_runtime_cfg_entry(trimmed);
            let expanded_val = expand_cfg_env_vars(
                raw_val.trim().trim_matches('"').trim_matches(SQ),
                env_lookup,
                &self.env_overrides,
            );
            self.apply_cfg_key_value(raw_key, &expanded_val, path, line_no)?;
        }

        active_stack.remove(path);
        Ok(())
    }

    /// Validates and applies a single runtime `.cfg` key/value entry.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Raw runtime key (`physical_cancel`, `COB_LOAD_CASE`, `setenv`, etc.).
    /// * `val` - Environment-expanded value string.
    /// * `path` - `.cfg` source path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if `raw_key` is unknown or `val` has an invalid type.
    pub fn apply_cfg_key_value(
        &mut self,
        raw_key: &str,
        val: &str,
        path: &str,
        line: usize,
    ) -> Result<()> {
        let lower_key = raw_key.trim().to_ascii_lowercase();
        let canonical = lower_key
            .strip_prefix("cob_")
            .unwrap_or(lower_key.as_str())
            .replace('-', "_");
        let lower_val = val.trim().to_ascii_lowercase();

        match canonical.as_str() {
            "setenv" => {
                let (ek, ev) = val
                    .split_once('=')
                    .or_else(|| val.split_once(' '))
                    .ok_or_else(|| conf_err(path, line, raw_key, val))?;
                let name = ek.trim();
                if name.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.env_overrides
                    .insert(String::from(name), Some(String::from(ev.trim())));
            }
            "unsetenv" => {
                let name = val.trim();
                if name.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.env_overrides.insert(String::from(name), None);
            }
            "physical_cancel" => {
                let flag = parse_runtime_bool(&lower_val, path, line, raw_key, val)?;
                self.physical_cancel = if flag {
                    PhysicalCancelMode::PhysicalUnload
                } else {
                    PhysicalCancelMode::LogicalOnly
                };
                self.bool_flags.insert(canonical, flag);
            }
            "load_case" => {
                self.load_case = match lower_val.as_str() {
                    "0" | "none" | "default" => RuntimeLoadCase::Preserve,
                    "1" | "lower" => RuntimeLoadCase::Lower,
                    "2" | "upper" => RuntimeLoadCase::Upper,
                    _ => return Err(conf_err(path, line, raw_key, val)),
                };
            }
            "varseq_format" => {
                let fmt = lower_val
                    .parse::<u8>()
                    .map_err(|_| conf_err(path, line, raw_key, val))?;
                if fmt > 3 {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.varseq_format = fmt;
            }
            "pre_load" => {
                if val.trim().is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.pre_load = val
                    .split(':')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "library_path" => {
                if val.trim().is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.library_path = val
                    .split(':')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "core_on_error" | "redirect_display" | "ls_nulls" | "ls_split" | "ls_validate"
            | "ls_fixed" | "sync" | "unix_lf" | "display_warn" | "legacy" | "bell" => {
                let flag = parse_runtime_bool(&lower_val, path, line, raw_key, val)?;
                self.bool_flags.insert(canonical, flag);
            }
            "sort_chunk" | "sort_memory" | "dump_width" => {
                let bytes = parse_runtime_size(&lower_val, path, line, raw_key, val)?;
                self.numeric_params.insert(canonical, bytes);
            }
            "file_path" | "trace_file" | "trace_format" | "core_filename" | "dump_file"
            | "display_print_pipe" | "display_print_file" | "display_punch_file" => {
                if val.trim().is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.string_params
                    .insert(canonical, String::from(val.trim()));
            }
            _ => {
                return Err(CoblangError::ConfigLoad {
                    path: String::from(path),
                    line,
                    message: format!("unknown configuration tag `{raw_key}`"),
                });
            }
        }
        Ok(())
    }
}

/// Splits a runtime `.cfg` line into `(key, value)` across `=`, `:`, or whitespace.
///
/// # Arguments
///
/// * `trimmed` - Non-empty trimmed `.cfg` line.
#[must_use]
fn split_runtime_cfg_entry(trimmed: &str) -> (&str, &str) {
    let first_sep = trimmed.find(['=', ':', ' ', '\t']);
    let Some(idx) = first_sep else {
        return (trimmed, "");
    };
    let key = trimmed.get(..idx).unwrap_or(trimmed);
    let rest = trimmed.get(idx + 1..).unwrap_or("").trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    (key, rest)
}

/// Expands `${NAME:-default}`, `${NAME:default}`, and `${NAME}` placeholders in `.cfg` values.
///
/// # Arguments
///
/// * `input` - Raw unquoted `.cfg` value or include path.
/// * `env_lookup` - Ambient environment lookup callback.
/// * `overrides` - Prior `setenv` / `unsetenv` mutations inside the `.cfg` session.
#[must_use]
fn expand_cfg_env_vars(
    input: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    overrides: &BTreeMap<String, Option<String>>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = input;
    while let Some(start) = cursor.find("${") {
        out.push_str(cursor.get(..start).unwrap_or(""));
        let after_open = cursor.get(start + 2..).unwrap_or("");
        if let Some(end) = after_open.find('}') {
            let expr = after_open.get(..end).unwrap_or("");
            let (var_name, fallback) = if let Some((n, d)) = expr.split_once(":-") {
                (n.trim(), d)
            } else if let Some((n, d)) = expr.split_once(':') {
                (n.trim(), d)
            } else {
                (expr.trim(), "")
            };
            let resolved = match overrides.get(var_name) {
                Some(Some(v)) if !v.is_empty() => Some(v.clone()),
                Some(_) => None,
                None => env_lookup(var_name).filter(|v| !v.is_empty()),
            };
            out.push_str(resolved.as_deref().unwrap_or(fallback));
            cursor = after_open.get(end + 1..).unwrap_or("");
        } else {
            out.push_str("${");
            cursor = after_open;
        }
    }
    out.push_str(cursor);
    out
}

/// Parses a runtime `.cfg` boolean literal (`true`/`yes`/`on`/`1` vs `false`/`no`/`off`/`0`).
///
/// # Arguments
///
/// * `lower_val` - Lowercase value string.
/// * `path` - `.cfg` file path.
/// * `line` - 1-based line number.
/// * `raw_key` - Original key text.
/// * `raw_val` - Original value text.
///
/// # Errors
///
/// Returns [`CoblangError::ConfigLoad`] if `lower_val` is not a recognized boolean token.
fn parse_runtime_bool(
    lower_val: &str,
    path: &str,
    line: usize,
    raw_key: &str,
    raw_val: &str,
) -> Result<bool> {
    match lower_val {
        "true" | "yes" | "on" | "1" | "y" => Ok(true),
        "false" | "no" | "off" | "0" | "n" => Ok(false),
        _ => Err(conf_err(path, line, raw_key, raw_val)),
    }
}

/// Parses an integer or `K`/`M`/`G`-suffixed byte count in a runtime `.cfg` file.
///
/// # Arguments
///
/// * `lower_val` - Lowercase value string.
/// * `path` - `.cfg` file path.
/// * `line` - 1-based line number.
/// * `raw_key` - Original key text.
/// * `raw_val` - Original value text.
///
/// # Errors
///
/// Returns [`CoblangError::ConfigLoad`] if `lower_val` is non-numeric or zero.
fn parse_runtime_size(
    lower_val: &str,
    path: &str,
    line: usize,
    raw_key: &str,
    raw_val: &str,
) -> Result<u64> {
    let (digits, mult) = if let Some(d) = lower_val.strip_suffix('k') {
        (d.trim(), 1024_u64)
    } else if let Some(d) = lower_val.strip_suffix('m') {
        (d.trim(), 1024_u64 * 1024)
    } else if let Some(d) = lower_val.strip_suffix('g') {
        (d.trim(), 1024_u64 * 1024 * 1024)
    } else {
        (lower_val, 1_u64)
    };
    let base = digits
        .parse::<u64>()
        .map_err(|_| conf_err(path, line, raw_key, raw_val))?;
    if base == 0 {
        return Err(conf_err(path, line, raw_key, raw_val));
    }
    Ok(base.saturating_mul(mult))
}

#[cfg(test)]
mod tests {
    //! Unit and branch-coverage tests for `.conf` and `.cfg` configuration loaders.

    use super::*;

    /// Exercises `.conf` completeness, `include`/`includeif`, `SourceFormatVariant`, `tab-width`, and `defaultbyte`.
    #[test]
    fn dialect_conf_completeness_formats_and_defaultbyte() {
        assert_eq!(
            DialectConfig::builtin_from_conf_filename("config/rm.conf"),
            Some(Dialect::MicroFocus)
        );
        assert_eq!(
            DialectConfig::builtin_from_conf_filename("unknown.conf"),
            None
        );

        let mut noop_inc = |_: &str| Ok(String::new());
        let mut incomplete = DialectConfig::for_dialect(Dialect::Gnu);
        assert!(
            incomplete
                .load_conf_text(r#"name: "Empty Conf""#, "empty.conf", &mut noop_inc)
                .is_err()
        );
        assert!(
            incomplete
                .load_conf_text("include", "bare.conf", &mut noop_inc)
                .is_err()
        );
        assert!(
            incomplete
                .load_conf_text("includeif", "bare2.conf", &mut noop_inc)
                .is_err()
        );
        assert!(
            incomplete
                .load_conf_text(r#"include """#, "empty_inc.conf", &mut noop_inc)
                .is_err()
        );
        assert!(
            incomplete
                .load_conf_text("malformed_entry", "bad.conf", &mut noop_inc)
                .is_err()
        );
        assert!(
            incomplete
                .load_conf_text(r#"include "self.conf""#, "self.conf", &mut |p| {
                    Ok(format!(r#"include "{p}""#))
                })
                .is_err()
        );

        let tab = char::from(9);
        assert!(
            incomplete
                .load_conf_text(
                    r#"include "missing_req.conf""#,
                    "req_fail.conf",
                    &mut |inc| Err(CoblangError::ConfigLoad {
                        path: String::from(inc),
                        line: 1,
                        message: String::from("missing"),
                    }),
                )
                .is_err()
        );
        let doc = format!(
            "\ninclude{tab}\"default.conf\"\ninclude \"custom_empty.conf\"\nincludeif{tab}\"missing_opt.conf\"\ninclude if-exists \"missing_opt2.conf\"\ninclude \"nonempty.conf\"\nname: 'O#wn' # comment\n"
        );
        let mut via_builtin = DialectConfig::for_dialect(Dialect::Cobol85);
        assert!(
            via_builtin
                .load_conf_text(&doc, "own.conf", &mut |inc| match inc {
                    "default.conf" | "custom_empty.conf" => noop_inc(inc),
                    "nonempty.conf" => Ok(String::from("tab-width: 8")),
                    other => Err(CoblangError::ConfigLoad {
                        path: String::from(other),
                        line: 1,
                        message: String::from("missing"),
                    }),
                })
                .is_ok()
        );
        assert_eq!(via_builtin.base_dialect, Dialect::Default);
        assert_eq!(via_builtin.profile_name, "O#wn");
    }

    /// Exercises `SourceFormatVariant` key parsing across `MicroFocus` and standard profiles.
    #[test]
    fn dialect_conf_source_format_variants() {
        let mut mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
        assert!(
            mf_cfg
                .apply_conf_key_value("format", "free", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(mf_cfg.format_variant, SourceFormatVariant::XOpen);

        let mut via_builtin = DialectConfig::for_dialect(Dialect::Default);
        for (fmt, expected_var) in [
            ("fixed", SourceFormatVariant::Fixed),
            ("cobol85", SourceFormatVariant::Cobol85),
            ("variable", SourceFormatVariant::Variable),
            ("xcard", SourceFormatVariant::XCard),
            ("crt", SourceFormatVariant::Crt),
            ("free", SourceFormatVariant::IsoFree),
            ("xopen", SourceFormatVariant::XOpen),
            ("mf", SourceFormatVariant::XOpen),
            ("cobolx", SourceFormatVariant::CobolX),
            ("terminal", SourceFormatVariant::Terminal),
            ("auto", SourceFormatVariant::Auto),
        ] {
            assert!(
                via_builtin
                    .apply_conf_key_value("format", fmt, "<cli>", 1)
                    .is_ok()
            );
            assert_eq!(via_builtin.format_variant, expected_var);
        }
    }

    /// Exercises `relax-syntax-checks`, `tab-width` multi-stops, and character-literal `defaultbyte`.
    #[test]
    fn dialect_conf_relax_tabs_and_defaultbyte() {
        let mut gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        assert!(gnu_cfg.is_intrinsic_enabled("ABS"));
        assert!(
            gnu_cfg
                .apply_conf_key_value("relax-syntax-checks", "no", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(gnu_cfg.area_check, AreaCheckMode::Warn);
        assert!(
            gnu_cfg
                .apply_conf_key_value("relax-syntax-checks", "no", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(gnu_cfg.area_check, AreaCheckMode::Error);
        assert!(
            gnu_cfg
                .apply_conf_key_value("relax-syntax-checks", "yes", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(gnu_cfg.area_check, AreaCheckMode::Warn);
        assert!(
            gnu_cfg
                .apply_conf_key_value("areacheck", "no", "<cli>", 1)
                .is_ok()
        );
        assert!(
            gnu_cfg
                .apply_conf_key_value("relax-syntax-checks", "yes", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(gnu_cfg.area_check, AreaCheckMode::Disabled);

        assert!(
            gnu_cfg
                .apply_conf_key_value("tab-width", "6,1,4", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(gnu_cfg.tab_width, 6);
        assert_eq!(gnu_cfg.tab_stops, vec![6, 1, 4]);
        assert!(
            gnu_cfg
                .apply_conf_key_value("tab-width", "6,1,a", "<cli>", 1)
                .is_err()
        );
        assert!(
            gnu_cfg
                .apply_conf_key_value("tab-width", "0", "<cli>", 1)
                .is_err()
        );
        assert!(
            gnu_cfg
                .apply_conf_key_value("tab-width", "65", "<cli>", 1)
                .is_err()
        );

        for (raw, expected) in [
            ("A", Some(b'A')),
            (r#""5""#, Some(b'5')),
            ("'Z'", Some(b'Z')),
            ("5", Some(5)),
            ("0x41", Some(0x41)),
            ("init", None),
            ("none", None),
            ("space", Some(b' ')),
            ("zero", Some(0)),
            ("high-value", Some(0xFF)),
            ("quote", Some(b'"')),
        ] {
            assert!(
                gnu_cfg
                    .apply_conf_key_value("defaultbyte", raw, "<cli>", 1)
                    .is_ok()
            );
            assert_eq!(gnu_cfg.default_byte, expected);
        }
        for bad_db in [r#""""#, "0xZZ", "too_long"] {
            assert!(
                gnu_cfg
                    .apply_conf_key_value("defaultbyte", bad_db, "<cli>", 1)
                    .is_err()
            );
        }
        assert!(
            gnu_cfg
                .apply_conf_key_value("comment-paragraphsok", "yes", "<cli>", 1)
                .is_err()
        );
        assert!(
            gnu_cfg
                .apply_conf_key_value("author-paragraph", "invalid_disp", "<cli>", 1)
                .is_err()
        );
        let mut ibm_cfg = DialectConfig::for_dialect(Dialect::Ibm);
        assert!(
            ibm_cfg
                .apply_conf_key_value("relax-syntax-checks", "no", "<cli>", 1)
                .is_ok()
        );
        assert_eq!(ibm_cfg.area_check, AreaCheckMode::Error);
    }

    /// Exercises extended `.conf` policy keys (`text-column`, `cobol-exceptions`, ACU intrinsics, registers, etc.).
    #[test]
    fn dialect_conf_extended_keys_and_acu_intrinsics() {
        let mut cfg = DialectConfig::for_dialect(Dialect::Acu);
        assert!(cfg.is_intrinsic_enabled("ABS"));
        assert!(!cfg.is_intrinsic_enabled("SUBSTITUTE"));
        cfg.apply_not_intrinsic_cli_flag("ABS, ");
        assert!(!cfg.is_intrinsic_enabled("ABS"));
        cfg.apply_not_reserved_words_spec("ALTER, ");

        for (k, v) in [
            ("areacheck", "yes"),
            ("areacheck", "error"),
            ("text-column", "80"),
            ("not-register", "LIN, ,COL=ALIAS"),
            ("register", "LIN, ,COL=ALIAS"),
            ("not-reserved", "ALTER, "),
            ("subscript-check", "full"),
            ("subscript-check", "max"),
            ("subscript-check", "yes"),
            ("subscript-check", "no"),
            ("ref-mod-zero-length", "yes"),
            ("ref-mod-zero-length", "no"),
            ("fold-copy", "lower"),
            ("fold-copy", "upper"),
            ("fold-copy", "none"),
            ("partial-replace-when-literal-src", "skip"),
            ("partial-replace-when-literal-src", "ok"),
            ("partial-replace-when-literal-src", "error"),
            ("partial-replace-when-literal-src", "unconformable"),
            ("partial-replace-when-literal-src", "warning"),
            ("reserved-words", "default"),
            ("standard-define", "8"),
            ("cobol-exceptions", "no"),
            ("cobol-exceptions", "EC-SIZE"),
            ("exec-charset", "utf-8"),
            ("exec-national-charset", "cp1140"),
            ("intrinsic-function", r#""""#),
            ("intrinsic-function", r#""ABS""#),
        ] {
            assert!(cfg.apply_conf_key_value(k, v, "<cli>", 1).is_ok());
        }

        for (k, bad_v) in [
            ("format", "bogus"),
            ("areacheck", "bogus"),
            ("text-column", "8"),
            ("text-column", "abc"),
            ("subscript-check", "bogus"),
            ("ref-mod-zero-length", "bogus"),
            ("fold-copy", "bogus"),
            ("partial-replace-when-literal-src", "bogus"),
            ("reserved-words", "bogus"),
            ("standard-define", "abc"),
            ("standard-define", "99"),
            ("exec-charset", "bogus_charset"),
        ] {
            assert!(cfg.apply_conf_key_value(k, bad_v, "<cli>", 1).is_err());
        }
    }

    /// Exercises valid runtime `.cfg` parsing, `include`/`includeif`, `setenv`/`unsetenv`, and `${VAR:-default}` expansion.
    #[test]
    fn runtime_cfg_valid_loading_and_env_expansion() {
        let env_fn = |name: &str| {
            if name == "ENV_TRACE" {
                Some(String::from("/var/log"))
            } else {
                None
            }
        };
        let mut clean_rt = RuntimeConfig::default();
        let valid_doc = r#"
# runtime config
setenv SUBDIR=nested
setenv EMPTYVAR=
setenv REMOVED=gone
unsetenv REMOVED
include "${SUBDIR:-fallback}/child.cfg"
includeif "${MISSING_OPT:opt_missing.cfg}"
includeif "${EMPTYVAR:-opt2.cfg}"
COB_PHYSICAL_CANCEL = no
COB_PHYSICAL_CANCEL = yes
load_case: 1
load_case 2
load_case 0
varseq_format = 3
pre_load mod_a:mod_b
library_path /tmp/a:/tmp/b
core_on_error false
sort_chunk 256K
sort_memory 16M
dump_width 2G
dump_width 120
trace_file ${ENV_TRACE}/run.log
trace_format ${REMOVED:-fmt_default}
dump_file ${UNSET_PLAIN}${"${UNCLOSED
"#;
        let load_res =
            clean_rt.load_cfg_text(valid_doc, "root.cfg", &env_fn, &mut |inc| match inc {
                "nested/child.cfg" => Ok(String::from("bell on")),
                other => Err(CoblangError::ConfigLoad {
                    path: String::from(other),
                    line: 1,
                    message: String::from("not found"),
                }),
            });
        assert!(load_res.is_ok());
        assert_eq!(clean_rt.physical_cancel, PhysicalCancelMode::PhysicalUnload);
        assert_eq!(clean_rt.load_case, RuntimeLoadCase::Preserve);
        assert_eq!(clean_rt.varseq_format, 3);
        assert_eq!(clean_rt.pre_load, vec!["mod_a", "mod_b"]);
        assert_eq!(clean_rt.library_path, vec!["/tmp/a", "/tmp/b"]);
        assert_eq!(
            clean_rt.string_params.get("trace_file").map(String::as_str),
            Some("/var/log/run.log")
        );
        assert_eq!(
            clean_rt
                .string_params
                .get("trace_format")
                .map(String::as_str),
            Some("fmt_default")
        );
    }

    /// Exercises all error branches in `RuntimeConfig::load_cfg_text` and `apply_cfg_key_value`.
    #[test]
    fn runtime_cfg_error_branches() {
        let tab = char::from(9);
        let tab_self = format!(r#"include{tab}"self.cfg""#);
        let tab_if_self = format!(r#"includeif{tab}"self.cfg""#);
        for bad_doc in [
            "include",
            r#"include """#,
            r#"include "missing_req.cfg""#,
            tab_self.as_str(),
            tab_if_self.as_str(),
            "unknown_tag 1",
            "setenv",
            "setenv ==bar",
            "unsetenv",
            "physical_cancel maybe",
            "load_case 9",
            "varseq_format 9",
            "varseq_format abc",
            "pre_load",
            "library_path",
            "core_on_error invalid",
            "sort_chunk 0",
            "sort_chunk xyz",
            "trace_file",
        ] {
            let mut err_rt = RuntimeConfig::default();
            assert!(
                err_rt
                    .load_cfg_text(bad_doc, "self.cfg", &|_| None, &mut |inc| {
                        if inc == "self.cfg" {
                            Ok(String::new())
                        } else {
                            Err(CoblangError::ConfigLoad {
                                path: String::from(inc),
                                line: 1,
                                message: String::from("missing"),
                            })
                        }
                    })
                    .is_err()
            );
        }
    }
}
