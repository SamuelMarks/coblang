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
        let (default_reserved, default_context) =
            crate::standard_words::default_vendor_word_tables();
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
            reserved_words: default_reserved,
            context_sensitive_words: default_context,
            file_format_profile: crate::feature_rules::FileFormatProfile::DefaultDialect,
            recursive_check_policy: crate::feature_rules::RecursiveCheckPolicy::Enforced,
            memory_check_policy: crate::feature_rules::MemoryCheckPolicy::Disabled,
            dump_divisions_mask: crate::feature_rules::DumpDivisionsMask::NONE,
            dead_code_policy: crate::feature_rules::DeadCodePolicy::RemoveUnreachable,
            fast_compare_policy: crate::feature_rules::FastComparePolicy::Enabled,
            driver_flags: crate::feature_rules::DriverDialectFlags::default(),
            feature_rules: BTreeMap::new(),
        };
        apply_dialect_overrides(&mut cfg, dialect);
        cfg
    }

    /// Returns `true` when `-fref-mod-group-bounds` enables group-extent reference-modification bounds on subordinate items.
    #[must_use]
    pub fn ref_mod_group_bounds(&self) -> bool {
        matches!(
            self.feature_rules
                .get(&crate::feature_rules::FeatureRuleKey::RefModGroupBounds),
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
                line: coblang_common::LineNumber::ONE,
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
                line: coblang_common::LineNumber::ONE,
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
                    line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                    message: String::from("'include' without a value!"),
                });
            }
            let inc_parsed = trimmed
                .strip_prefix("includeif ")
                .or_else(|| trimmed.strip_prefix(INCLUDEIF_TAB))
                .map(|r| (true, r.trim()))
                .or_else(|| {
                    trimmed
                        .strip_prefix("include ")
                        .or_else(|| trimmed.strip_prefix(INCLUDE_TAB))
                        .map(|r| {
                            r.trim_start()
                                .strip_prefix("if-exists")
                                .map_or_else(|| (false, r.trim()), |after| (true, after.trim()))
                        })
                });
            if let Some((optional, raw_target)) = inc_parsed {
                let target = raw_target.trim_matches('"').trim_matches(SQ);
                if target.is_empty() {
                    return Err(CoblangError::ConfigLoad {
                        path: String::from(path),
                        line: coblang_common::LineNumber::from_one_based_clamped(line_no),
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
                    line: coblang_common::LineNumber::from_one_based_clamped(line_no),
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
                    .map_err(|_err| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_word_length = parsed;
                Ok(())
            }
            "literal-length" => {
                let parsed = lower_val
                    .parse::<u32>()
                    .map_err(|_err| conf_err(source_path, line, key, value))?;
                if parsed == 0 {
                    return Err(conf_err(source_path, line, key, value));
                }
                self.max_literal_length = parsed;
                Ok(())
            }
            "pic-length" | "numeric-literal-length" => {
                let parsed = lower_val
                    .parse::<u8>()
                    .map_err(|_err| conf_err(source_path, line, key, value))?;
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
                        .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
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
                    .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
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
                    let _ignored = self.disabled_intrinsics.remove(&upper);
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
                    let _ignored = self.feature_rules.insert(
                        crate::feature_rules::FeatureRuleKey::RefModGroupBounds,
                        FeatureDisposition::Ok,
                    );
                }
                "no" | "false" | "off" | "error" | "unconformable" => {
                    let _ignored = self
                        .feature_rules
                        .remove(&crate::feature_rules::FeatureRuleKey::RefModGroupBounds);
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
                let _ignored = self.feature_rules.insert(
                    crate::feature_rules::FeatureRuleKey::RedefinesWithValue,
                    FeatureDisposition::Ok,
                );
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
                    let _ignored = self
                        .feature_rules
                        .entry(crate::feature_rules::FeatureRuleKey::ControlDivision)
                        .or_insert(FeatureDisposition::Ok);
                }
                let _ignored = self
                    .feature_rules
                    .remove(&crate::feature_rules::FeatureRuleKey::RedefinesWithValue);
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
                let Some((res, ctx_words)) =
                    crate::standard_words::word_tables_for_conf_profile(lower_val)
                else {
                    return Err(conf_err(source_path, line, key, raw_val));
                };
                self.reserved_words = res;
                self.context_sensitive_words = ctx_words;
            }
            "standard-define" => {
                let parsed = lower_val
                    .parse::<u8>()
                    .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
                if parsed > 12 {
                    return Err(conf_err(source_path, line, key, raw_val));
                }
            }
            "register" => {
                self.apply_register_cli_flag(raw_val);
            }
            "file-format" => match lower_val {
                "mf" => {
                    self.file_format_profile = crate::feature_rules::FileFormatProfile::MicroFocus;
                }
                "gc" => {
                    self.file_format_profile = crate::feature_rules::FileFormatProfile::GcIsam;
                }
                "default" | "gnu" | "cobol" => {
                    self.file_format_profile =
                        crate::feature_rules::FileFormatProfile::DefaultDialect;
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
                        let _ignored = self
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
                    self.recursive_check_policy =
                        crate::feature_rules::RecursiveCheckPolicy::Enforced;
                }
                "no" | "false" | "off" | "0" => {
                    self.recursive_check_policy =
                        crate::feature_rules::RecursiveCheckPolicy::Disabled;
                }
                _ => return Err(conf_err(source_path, line, key, raw_val)),
            },
            _ => {
                let Some(fkey) = crate::feature_rules::FeatureRuleKey::from_conf_tag(key) else {
                    return Err(CoblangError::ConfigLoad {
                        path: String::from(source_path),
                        line: coblang_common::LineNumber::from_one_based_clamped(line),
                        message: format!("unknown configuration tag `{key}`"),
                    });
                };
                let disp = FeatureDisposition::parse_value(lower_val)
                    .ok_or_else(|| conf_err(source_path, line, key, raw_val))?;
                if matches!(
                    fkey,
                    crate::feature_rules::FeatureRuleKey::AuthorParagraph
                        | crate::feature_rules::FeatureRuleKey::CommentParagraphs
                ) {
                    self.feature_rules
                        .insert(crate::feature_rules::FeatureRuleKey::AuthorParagraph, disp);
                    self.feature_rules.insert(
                        crate::feature_rules::FeatureRuleKey::CommentParagraphs,
                        disp,
                    );
                } else {
                    self.feature_rules.insert(fkey, disp);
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
                let _ignored = self.disabled_registers.remove(&up);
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
                let _ignored = self.custom_registers.remove(&up);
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
                    let _ignored = self.explicit_not_reserved_words.remove(clean);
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
                let _ignored = self.explicit_not_reserved_words.remove(clean);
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
                let _ignored = self.reserved_words.remove(clean);
                let _ignored = self.explicit_reserved_words.remove(clean);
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
                let _ignored = self.disabled_intrinsics.remove(&up);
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
                let _ignored = self.bare_intrinsics_set.remove(&up);
                self.disabled_intrinsics.insert(up);
            }
        }
    }

    /// Returns `true` when invoked under the GCC `gcobol` compatibility driver personality.
    #[must_use]
    pub const fn is_gcobol_flavor(&self) -> bool {
        self.driver_flags
            .contains(crate::feature_rules::DriverDialectFlag::GcobolFlavor)
    }

    /// Returns `true` when invoked under the `GnuCOBOL` `cobc` compatibility driver personality.
    #[must_use]
    pub const fn is_cobc_flavor(&self) -> bool {
        self.driver_flags
            .contains(crate::feature_rules::DriverDialectFlag::CobcFlavor)
    }

    /// Returns `true` when enforcing one of the 10 formal COBOL standards (`COBOL-60`..=`COBOL-2023`) without `gcobol` vendor relaxations.
    #[must_use]
    pub const fn is_strict_standard_cobol(&self) -> bool {
        self.base_dialect.is_standard_cobol() && !self.is_gcobol_flavor()
    }

    /// Enables the GCC `gcobol` driver compatibility mode (63-char identifiers, 38-digit `PIC`, and `gcobol` vendor extensions under `-dialect iso`).
    pub fn enable_gcobol_flavor(&mut self) {
        use crate::feature_rules::FeatureRuleKey as K;
        self.pretty_display = DisplayFormatMode::IsoStandard;
        self.driver_flags
            .set(crate::feature_rules::DriverDialectFlag::GcobolFlavor, true);
        if self.base_dialect == Dialect::Cobol2023 {
            self.max_word_length = 63;
            self.max_pic_digits = 38;
            let (res, ctx_words) = crate::standard_words::default_vendor_word_tables();
            self.reserved_words = res;
            self.context_sensitive_words = ctx_words;
            let _ignored = self.disabled_registers.remove("DEBUG-ITEM");
            for key in [
                K::EntryStatement,
                K::Constant78,
                K::AlterStatement,
                K::GotoStatementWithoutName,
                K::StopLiteral,
                K::StopLiteralStatement,
                K::MemorySizeClause,
                K::LabelRecordsClause,
                K::ValueOfClause,
                K::DataRecordsClause,
                K::MultipleFileTapeClause,
                K::SectionSegments,
                K::AuthorParagraph,
                K::CommentParagraphs,
                K::DebuggingLine,
                K::DebuggingMode,
                K::UseForDebugging,
            ] {
                let _ignored = self.feature_rules.insert(key, FeatureDisposition::Ok);
            }
        }
    }

    /// Returns `true` when `word_upper` (already uppercase) is an active hard reserved word in `self`.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase token text.
    #[must_use]
    pub fn is_reserved_word(&self, word_upper: &str) -> bool {
        if self.explicit_not_reserved_words.contains(word_upper) {
            return false;
        }
        self.reserved_words.contains(word_upper)
            || self.explicit_reserved_words.contains(word_upper)
    }

    /// Returns `true` when `word_upper` (already uppercase) is an active context-sensitive word in `self`.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase token text.
    #[must_use]
    pub fn is_context_sensitive_word(&self, word_upper: &str) -> bool {
        if self.explicit_not_reserved_words.contains(word_upper) {
            return false;
        }
        self.context_sensitive_words.contains(word_upper)
    }

    /// Returns `true` when canonical uppercase `intrinsic_name` is active in this dialect configuration.
    ///
    /// # Arguments
    ///
    /// * `intrinsic_name` - Canonical uppercase intrinsic name (e.g. `"ABS"` or `"SUBSTITUTE"`).
    #[must_use]
    pub fn is_intrinsic_enabled(&self, intrinsic_name: &str) -> bool {
        let upper = intrinsic_name.trim().to_ascii_uppercase();
        if self.disabled_intrinsics.contains(upper.as_str()) {
            return false;
        }
        if self.cli_intrinsics_mode == CliIntrinsicImportMode::All
            || self.bare_intrinsics_set.contains(upper.as_str())
        {
            return true;
        }
        if self.is_gcobol_flavor() {
            return true;
        }
        if let Some(era) = self.base_dialect.standard_era() {
            if era <= StandardEra::Cobol74 {
                return false;
            }
            return crate::standard_words::intrinsic_standard_era(&upper)
                .is_some_and(|intro| era >= intro);
        }
        if self.base_dialect == Dialect::Acu {
            return is_acu_dialect_intrinsic(&upper);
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
    cfg.feature_rules.insert(
        crate::feature_rules::FeatureRuleKey::WordContinuation,
        word_cont,
    );
    cfg.feature_rules.insert(
        crate::feature_rules::FeatureRuleKey::DefineConstantDirective,
        def_const,
    );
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
            max_word_length: if is_modern_2002 { 31 } else { 30 },
            max_literal_length: if is_modern_2002 {
                8191
            } else if era == StandardEra::Cobol85 {
                160
            } else {
                120
            },
            max_pic_digits: if is_modern_2002 { 31 } else { 18 },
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
            copy_statement: gate(era >= StandardEra::Cobol65),
            call_statement: gate(era >= StandardEra::Cobol68),
            communication_section: match era {
                StandardEra::Cobol68 | StandardEra::Cobol74 => FeatureDisposition::Ok,
                StandardEra::Cobol85 => FeatureDisposition::Obsolete,
                StandardEra::Cobol60
                | StandardEra::Cobol61
                | StandardEra::Cobol61Extended
                | StandardEra::Cobol65
                | StandardEra::Cobol2002
                | StandardEra::Cobol2014
                | StandardEra::Cobol2023 => FeatureDisposition::Unconformable,
            },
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
            usage_type: FeatureDisposition::Unconformable,
            type_to_clause: gate(is_modern_2002),
            float_decimal_usage: gate(era >= StandardEra::Cobol2014),
            validate_statement: gate(is_modern_2002),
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
        use crate::feature_rules::FeatureRuleKey as K;
        let (era_reserved, era_context) =
            crate::standard_words::standard_word_tables_for_era(self.era);
        cfg.reserved_words = era_reserved;
        cfg.context_sensitive_words = era_context;
        cfg.area_check = self.area_check;
        cfg.max_word_length = self.max_word_length;
        cfg.max_literal_length = self.max_literal_length;
        cfg.max_pic_digits = self.max_pic_digits;
        cfg.pretty_display = DisplayFormatMode::IsoStandard;
        cfg.larger_redefines = self.larger_redefines;
        cfg.screen_section_rules = self.screen_section_rules;
        let _ignored = cfg
            .feature_rules
            .insert(K::ConstantSection, self.constant_section);
        let _ignored = cfg
            .feature_rules
            .insert(K::EntryStatement, FeatureDisposition::Unconformable);
        let _ignored = cfg
            .feature_rules
            .insert(K::Constant78, FeatureDisposition::Unconformable);
        if self.era >= StandardEra::Cobol2002 {
            let _ignored = cfg.disabled_registers.insert(String::from("WHEN-COMPILED"));
            let _ignored = cfg.disabled_registers.insert(String::from("DEBUG-ITEM"));
            Self::apply_uniform_obsolete_or_deleted_rules(cfg, FeatureDisposition::Unconformable);
            if self.era == StandardEra::Cobol2002 {
                let _ignored = cfg.explicit_reserved_words.insert(String::from("TERMINAL"));
                let _ignored = cfg.explicit_reserved_words.insert(String::from("SEND"));
            }
            if self.era < StandardEra::Cobol2023 {
                let _ignored = cfg
                    .feature_rules
                    .insert(K::Utf8Literals, self.utf8_literals);
                let _ignored = cfg
                    .feature_rules
                    .insert(K::HexadecimalUtf8Literals, self.utf8_literals);
            }
        }
        if self.era <= StandardEra::Cobol74 {
            self.apply_pre_cobol85_era_rules(cfg);
        } else if self.era == StandardEra::Cobol85 {
            let _ignored = cfg
                .feature_rules
                .insert(K::NoteStatement, self.note_statement);
            let _ignored = cfg
                .feature_rules
                .insert(K::ExamineStatement, self.examine_statement);
            Self::apply_uniform_obsolete_or_deleted_rules(cfg, FeatureDisposition::Obsolete);
        }
        for (key, disp) in [
            (K::RenamesClause, self.renames_clause),
            (K::IndexedByClause, self.indexed_by_clause),
            (K::CopyStatement, self.copy_statement),
            (K::CallStatement, self.call_statement),
            (K::CommunicationSection, self.communication_section),
            (K::IndexedOrganization, self.indexed_organization),
            (K::ScopeTerminators, self.scope_terminators),
            (K::ReferenceModification, self.reference_modification),
            (K::ReplaceStatement, self.replace_statement),
            (K::FreeFormat, self.free_format),
            (K::OoCobol, self.oo_cobol),
            (K::NationalUsage, self.national_usage),
            (K::AllocateStatement, self.allocate_statement),
            (K::EcException, self.ec_exception),
            (K::FunctionId, self.function_id),
            (K::UsageType, self.usage_type),
            (K::TypeToClause, self.type_to_clause),
            (K::FloatDecimalUsage, self.float_decimal_usage),
            (K::ValidateStatement, self.validate_statement),
            (K::Utf8Usage, self.utf8_usage),
            (K::JsonStatement, self.json_statement),
            (K::ContinueAfter, self.continue_after),
            (K::TransactionStatement, self.transaction_statement),
        ] {
            let _ignored = cfg.feature_rules.insert(key, disp);
        }
    }

    /// Sets uniform `Obsolete` (`COBOL-85`) or `Unconformable` (`COBOL-2002`+) dispositions across the 13 ANSI-85 obsolete elements.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`DialectConfig`] updated in place.
    /// * `disp` - Target [`FeatureDisposition`] (`Obsolete` or `Unconformable`).
    fn apply_uniform_obsolete_or_deleted_rules(cfg: &mut DialectConfig, disp: FeatureDisposition) {
        use crate::feature_rules::FeatureRuleKey as K;
        for key in [
            K::AlterStatement,
            K::GotoStatementWithoutName,
            K::StopLiteral,
            K::StopLiteralStatement,
            K::MemorySizeClause,
            K::LabelRecordsClause,
            K::ValueOfClause,
            K::DataRecordsClause,
            K::MultipleFileTapeClause,
            K::SectionSegments,
            K::AuthorParagraph,
            K::CommentParagraphs,
            K::DebuggingLine,
            K::DebuggingMode,
            K::UseForDebugging,
        ] {
            let _ignored = cfg.feature_rules.insert(key, disp);
        }
    }

    /// Populates pre-`COBOL-85` (`COBOL-60`..=`COBOL-74`) feature dispositions on `cfg`.
    ///
    /// # Arguments
    ///
    /// * `cfg` - Mutable [`DialectConfig`] updated in place.
    fn apply_pre_cobol85_era_rules(&self, cfg: &mut DialectConfig) {
        use crate::feature_rules::FeatureRuleKey as K;
        let debug_disp = if self.era == StandardEra::Cobol74 {
            FeatureDisposition::Ok
        } else {
            FeatureDisposition::Unconformable
        };
        for (key, disp) in [
            (K::AlterStatement, FeatureDisposition::Ok),
            (K::GotoStatementWithoutName, FeatureDisposition::Ok),
            (K::StopLiteral, FeatureDisposition::Ok),
            (K::StopLiteralStatement, FeatureDisposition::Ok),
            (K::MemorySizeClause, FeatureDisposition::Ok),
            (K::LabelRecordsClause, FeatureDisposition::Ok),
            (K::ValueOfClause, FeatureDisposition::Ok),
            (K::DataRecordsClause, FeatureDisposition::Ok),
            (K::MultipleFileTapeClause, FeatureDisposition::Ok),
            (K::SectionSegments, FeatureDisposition::Ok),
            (K::AuthorParagraph, FeatureDisposition::Ok),
            (K::CommentParagraphs, FeatureDisposition::Ok),
            (K::DebuggingLine, debug_disp),
            (K::DebuggingMode, debug_disp),
            (K::UseForDebugging, debug_disp),
            (K::NoteStatement, self.note_statement),
            (K::ExamineStatement, self.examine_statement),
            (K::SortStatement, self.sort_statement),
            (K::ReportWriter, self.report_writer),
            (K::SearchStatement, self.search_statement),
            (K::InspectStatement, self.inspect_statement),
            (K::StringStatement, self.string_statement),
            (K::UnstringStatement, self.unstring_statement),
            (K::MergeStatement, self.merge_statement),
            (K::EvaluateStatement, self.evaluate_statement),
            (K::InitializeStatement, self.initialize_statement),
            (K::OoCobol, self.oo_cobol),
            (K::UsageType, self.usage_type),
        ] {
            let _ignored = cfg.feature_rules.insert(key, disp);
        }
    }
}

/// Applies IBM Enterprise COBOL preset overrides to `cfg`.
///
/// # Arguments
///
/// * `cfg` - Mutable [`DialectConfig`] updated in place.
const fn apply_ibm_dialect_overrides(cfg: &mut DialectConfig) {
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
    let _ignored = cfg.feature_rules.insert(
        crate::feature_rules::FeatureRuleKey::MoveNonintegerToAlphanumeric,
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
        Dialect::Ibm => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            apply_ibm_dialect_overrides(cfg);
        }
        Dialect::MicroFocus => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            apply_mf_dialect_overrides(cfg);
        }
        Dialect::Bs2000 => {
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
            cfg.complex_odo = OdoComplexity::ComplexAllowed;
            cfg.larger_redefines = FeatureDisposition::Warning;
            cfg.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
            cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        }
        Dialect::Acu => {
            let (res, ctx_words) = crate::standard_words::acu_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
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
            let (res, ctx_words) = crate::standard_words::cobol85_vendor_word_tables();
            cfg.reserved_words = res;
            cfg.context_sensitive_words = ctx_words;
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
        line: coblang_common::LineNumber::from_one_based_clamped(line),
        message: format!("invalid value `{val}` for configuration key `{key}`"),
    }
}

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
            .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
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

impl DialectConfig {
    /// Returns `true` when `word_upper` (already uppercase) is a standard or vendor reserved word in at least one dialect.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase identifier token.
    #[must_use]
    pub fn is_reserved_in_any_dialect(word_upper: &str) -> bool {
        crate::standard_words::is_word_in_any_standard_or_vendor_table(word_upper)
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

impl RuntimeBoolFlag {
    /// Returns the bitmask slot `(1 << ordinal)` for this boolean runtime flag.
    #[must_use]
    const fn bit(self) -> u16 {
        match self {
            Self::PhysicalCancel => 1 << 0,
            Self::CoreOnError => 1 << 1,
            Self::RedirectDisplay => 1 << 2,
            Self::LsNulls => 1 << 3,
            Self::LsSplit => 1 << 4,
            Self::LsValidate => 1 << 5,
            Self::LsFixed => 1 << 6,
            Self::Sync => 1 << 7,
            Self::UnixLf => 1 << 8,
            Self::DisplayWarn => 1 << 9,
            Self::Legacy => 1 << 10,
            Self::Bell => 1 << 11,
        }
    }
}

/// Compact bitmask storing configured [`RuntimeBoolFlag`] states and explicit-presence bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RuntimeBoolFlags {
    /// Bitmask of flags explicitly assigned in `.cfg`.
    configured_bits: u16,
    /// Bitmask of flags whose assigned value is `true`.
    enabled_bits: u16,
}

impl RuntimeBoolFlags {
    /// Records `flag = enabled` in this bitmask.
    ///
    /// # Arguments
    ///
    /// * `flag` - Target [`RuntimeBoolFlag`].
    /// * `enabled` - Boolean value assigned to `flag`.
    pub const fn set(&mut self, flag: RuntimeBoolFlag, enabled: bool) {
        let mask = flag.bit();
        self.configured_bits |= mask;
        if enabled {
            self.enabled_bits |= mask;
        } else {
            self.enabled_bits &= !mask;
        }
    }

    /// Returns `Some(bool)` if `flag` was explicitly configured in `.cfg`, or `None` otherwise.
    ///
    /// # Arguments
    ///
    /// * `flag` - Target [`RuntimeBoolFlag`].
    #[must_use]
    pub const fn get(self, flag: RuntimeBoolFlag) -> Option<bool> {
        let mask = flag.bit();
        if (self.configured_bits & mask) == 0 {
            None
        } else {
            Some((self.enabled_bits & mask) != 0)
        }
    }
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

impl RuntimeConfigKey {
    /// Parses a raw `.cfg` key (case-insensitive, optional `COB_` prefix, `-` or `_` separators).
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Raw runtime configuration tag name.
    #[must_use]
    pub fn parse_tag(raw_key: &str) -> Option<Self> {
        let lower_key = raw_key.trim().to_ascii_lowercase();
        let canonical = lower_key
            .strip_prefix("cob_")
            .unwrap_or(lower_key.as_str())
            .replace('-', "_");
        match canonical.as_str() {
            "setenv" => Some(Self::SetEnv),
            "unsetenv" => Some(Self::UnsetEnv),
            "physical_cancel" => Some(Self::PhysicalCancel),
            "load_case" => Some(Self::LoadCase),
            "varseq_format" => Some(Self::VarseqFormat),
            "pre_load" => Some(Self::PreLoad),
            "library_path" => Some(Self::LibraryPath),
            "core_on_error" => Some(Self::BoolFlag(RuntimeBoolFlag::CoreOnError)),
            "redirect_display" => Some(Self::BoolFlag(RuntimeBoolFlag::RedirectDisplay)),
            "ls_nulls" => Some(Self::BoolFlag(RuntimeBoolFlag::LsNulls)),
            "ls_split" => Some(Self::BoolFlag(RuntimeBoolFlag::LsSplit)),
            "ls_validate" => Some(Self::BoolFlag(RuntimeBoolFlag::LsValidate)),
            "ls_fixed" => Some(Self::BoolFlag(RuntimeBoolFlag::LsFixed)),
            "sync" => Some(Self::BoolFlag(RuntimeBoolFlag::Sync)),
            "unix_lf" => Some(Self::BoolFlag(RuntimeBoolFlag::UnixLf)),
            "display_warn" => Some(Self::BoolFlag(RuntimeBoolFlag::DisplayWarn)),
            "legacy" => Some(Self::BoolFlag(RuntimeBoolFlag::Legacy)),
            "bell" => Some(Self::BoolFlag(RuntimeBoolFlag::Bell)),
            "sort_chunk" => Some(Self::SortChunk),
            "sort_memory" => Some(Self::SortMemory),
            "dump_width" => Some(Self::DumpWidth),
            "file_path" => Some(Self::FilePath),
            "trace_file" => Some(Self::TraceFile),
            "trace_format" => Some(Self::TraceFormat),
            "core_filename" => Some(Self::CoreFilename),
            "dump_file" => Some(Self::DumpFile),
            "display_print_pipe" => Some(Self::DisplayPrintPipe),
            "display_print_file" => Some(Self::DisplayPrintFile),
            "display_punch_file" => Some(Self::DisplayPunchFile),
            _ => None,
        }
    }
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
                line: coblang_common::LineNumber::ONE,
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
                    line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                    message: String::from("'include' without a value!"),
                });
            }
            let inc_parsed = trimmed
                .strip_prefix("includeif ")
                .or_else(|| trimmed.strip_prefix(INCLUDEIF_TAB))
                .map_or_else(
                    || {
                        trimmed
                            .strip_prefix("include ")
                            .or_else(|| trimmed.strip_prefix(INCLUDE_TAB))
                            .map(|r| (false, r.trim()))
                    },
                    |r| Some((true, r.trim())),
                );
            if let Some((optional, raw_target)) = inc_parsed {
                let unquoted = raw_target.trim_matches('"').trim_matches(SQ);
                let expanded = expand_cfg_env_vars(unquoted, env_lookup, &self.env_overrides);
                if expanded.is_empty() {
                    return Err(CoblangError::ConfigLoad {
                        path: String::from(path),
                        line: coblang_common::LineNumber::from_one_based_clamped(line_no),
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
        let Some(parsed_key) = RuntimeConfigKey::parse_tag(raw_key) else {
            return Err(CoblangError::ConfigLoad {
                path: String::from(path),
                line: coblang_common::LineNumber::from_one_based_clamped(line),
                message: format!("unknown configuration tag `{raw_key}`"),
            });
        };
        let lower_val = val.trim().to_ascii_lowercase();

        match parsed_key {
            RuntimeConfigKey::SetEnv => {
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
            RuntimeConfigKey::UnsetEnv => {
                let name = val.trim();
                if name.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.env_overrides.insert(String::from(name), None);
            }
            RuntimeConfigKey::PhysicalCancel => {
                let flag = parse_runtime_bool(&lower_val, path, line, raw_key, val)?;
                self.physical_cancel = if flag {
                    PhysicalCancelMode::PhysicalUnload
                } else {
                    PhysicalCancelMode::LogicalOnly
                };
                self.bool_flags.set(RuntimeBoolFlag::PhysicalCancel, flag);
            }
            RuntimeConfigKey::LoadCase => {
                self.load_case = match lower_val.as_str() {
                    "0" | "none" | "default" => RuntimeLoadCase::Preserve,
                    "1" | "lower" => RuntimeLoadCase::Lower,
                    "2" | "upper" => RuntimeLoadCase::Upper,
                    _ => return Err(conf_err(path, line, raw_key, val)),
                };
            }
            RuntimeConfigKey::VarseqFormat => {
                let fmt = lower_val
                    .parse::<u8>()
                    .map_err(|_err| conf_err(path, line, raw_key, val))?;
                if fmt > 3 {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.varseq_format = fmt;
            }
            RuntimeConfigKey::PreLoad | RuntimeConfigKey::LibraryPath => {
                if val.trim().is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                let items: Vec<String> = val
                    .split(':')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                if parsed_key == RuntimeConfigKey::PreLoad {
                    self.pre_load = items;
                } else {
                    self.library_path = items;
                }
            }
            RuntimeConfigKey::BoolFlag(bflag) => {
                let flag = parse_runtime_bool(&lower_val, path, line, raw_key, val)?;
                self.bool_flags.set(bflag, flag);
            }
            RuntimeConfigKey::SortChunk
            | RuntimeConfigKey::SortMemory
            | RuntimeConfigKey::DumpWidth => {
                let bytes = parse_runtime_size(&lower_val, path, line, raw_key, val)?;
                match parsed_key {
                    RuntimeConfigKey::SortChunk => self.sort_chunk_bytes = Some(bytes),
                    RuntimeConfigKey::SortMemory => self.sort_memory_bytes = Some(bytes),
                    _ => self.dump_width = Some(bytes),
                }
            }
            RuntimeConfigKey::FilePath
            | RuntimeConfigKey::TraceFile
            | RuntimeConfigKey::TraceFormat
            | RuntimeConfigKey::CoreFilename
            | RuntimeConfigKey::DumpFile
            | RuntimeConfigKey::DisplayPrintPipe
            | RuntimeConfigKey::DisplayPrintFile
            | RuntimeConfigKey::DisplayPunchFile => {
                let trimmed_val = val.trim();
                if trimmed_val.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.assign_string_param(parsed_key, String::from(trimmed_val));
            }
        }
        Ok(())
    }

    /// Stores a validated non-empty string runtime parameter into its strongly-typed field.
    ///
    /// # Arguments
    ///
    /// * `key` - String-valued [`RuntimeConfigKey`].
    /// * `value` - Non-empty trimmed parameter string.
    fn assign_string_param(&mut self, key: RuntimeConfigKey, value: String) {
        match key {
            RuntimeConfigKey::FilePath => self.file_path = Some(value),
            RuntimeConfigKey::TraceFile => self.trace_file = Some(value),
            RuntimeConfigKey::TraceFormat => self.trace_format = Some(value),
            RuntimeConfigKey::CoreFilename => self.core_filename = Some(value),
            RuntimeConfigKey::DumpFile => self.dump_file = Some(value),
            RuntimeConfigKey::DisplayPrintPipe => self.display_print_pipe = Some(value),
            RuntimeConfigKey::DisplayPrintFile => self.display_print_file = Some(value),
            _ => self.display_punch_file = Some(value),
        }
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
    let (digits, mult) = lower_val
        .strip_suffix('k')
        .map(|d| (d.trim(), 1024_u64))
        .or_else(|| {
            lower_val
                .strip_suffix('m')
                .map(|d| (d.trim(), 1024_u64 * 1024))
        })
        .or_else(|| {
            lower_val
                .strip_suffix('g')
                .map(|d| (d.trim(), 1024_u64 * 1024 * 1024))
        })
        .unwrap_or((lower_val, 1_u64));
    let base = digits
        .parse::<u64>()
        .map_err(|_err| conf_err(path, line, raw_key, raw_val))?;
    if base == 0 {
        return Err(conf_err(path, line, raw_key, raw_val));
    }
    Ok(base.saturating_mul(mult))
}
