//! Formal CODASYL/ANSI/ISO COBOL dialects (`1960`..`2023`), capabilities, and taxonomy tags.

use crate::error::{CoblangError, Result};

/// Standard or vendor COBOL dialect profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// Default compiler dialect profile.
    Default,
    /// CODASYL April 1960 initial COBOL specification (`cobol60`).
    Cobol60,
    /// CODASYL 1961 revised COBOL specification (`cobol61`).
    Cobol61,
    /// CODASYL 1962 COBOL-61 Extended specification (`cobol61ext`, adding `SORT` and `REPORT WRITER`).
    Cobol61Extended,
    /// CODASYL 1965 COBOL edition (`cobol65`, adding table handling/`SEARCH` and mass storage).
    Cobol65,
    /// ANS X3.23-1968 USA Standard COBOL (`cobol68`).
    Cobol68,
    /// ANS X3.23-1974 / ISO 1989:1978 COBOL-74 standard (`cobol74`).
    Cobol74,
    /// ANS X3.23-1985 / ISO 1989:1985 COBOL-85 standard (`cobol85`).
    Cobol85,
    /// ISO/IEC 1989:2002 standard (`cobol2002`).
    Cobol2002,
    /// ISO/IEC 1989:2014 standard (`cobol2014`).
    Cobol2014,
    /// ISO/IEC 1989:2023 standard (`cobol2023` / `iso` in `gcobol`).
    Cobol2023,
    /// IBM Enterprise COBOL compatibility dialect.
    Ibm,
    /// Micro Focus COBOL compatibility dialect.
    MicroFocus,
    /// `GnuCOBOL` extended dialect (`gnu`).
    Gnu,
    /// Siemens BS2000 COBOL compatibility dialect.
    Bs2000,
    /// ACUCOBOL-GT compatibility dialect.
    Acu,
    /// X/Open CAE COBOL portability profile.
    XOpen,
}

impl Dialect {
    /// Complete ordered slice of every supported [`Dialect`] variant (`17` profiles, including all `10` CODASYL/ANSI/ISO standards).
    pub const ALL: &'static [Self] = &[
        Self::Default,
        Self::Cobol60,
        Self::Cobol61,
        Self::Cobol61Extended,
        Self::Cobol65,
        Self::Cobol68,
        Self::Cobol74,
        Self::Cobol85,
        Self::Cobol2002,
        Self::Cobol2014,
        Self::Cobol2023,
        Self::Ibm,
        Self::MicroFocus,
        Self::Gnu,
        Self::Bs2000,
        Self::Acu,
        Self::XOpen,
    ];

    /// Returns `true` when `self` is a pre-COBOL-85 historical CODASYL/ANSI standard (`COBOL-60` through `COBOL-74`).
    #[must_use]
    pub const fn is_pre_cobol85(self) -> bool {
        matches!(
            self,
            Self::Cobol60
                | Self::Cobol61
                | Self::Cobol61Extended
                | Self::Cobol65
                | Self::Cobol68
                | Self::Cobol74
        )
    }

    /// Returns `true` when `self` is `COBOL-85` or an earlier CODASYL/ANSI standard (`COBOL-60` through `COBOL-85`).
    #[must_use]
    pub const fn is_cobol85_or_earlier(self) -> bool {
        self.is_pre_cobol85() || matches!(self, Self::Cobol85)
    }

    /// Returns `true` when `self` is one of the 10 formal CODASYL/ANSI/ISO standards (`COBOL-60` through `COBOL-2023`).
    #[must_use]
    pub const fn is_standard_cobol(self) -> bool {
        self.standard_era().is_some()
    }

    /// Maps one of the 10 formal CODASYL/ANSI/ISO COBOL dialects to its ordered [`StandardEra`],
    /// returning `None` for vendor or permissive profiles (`Default`, `Gnu`, `Ibm`, `MicroFocus`, `Bs2000`, `Acu`, `XOpen`).
    #[must_use]
    pub const fn standard_era(self) -> Option<StandardEra> {
        match self {
            Self::Cobol60 => Some(StandardEra::Cobol60),
            Self::Cobol61 => Some(StandardEra::Cobol61),
            Self::Cobol61Extended => Some(StandardEra::Cobol61Extended),
            Self::Cobol65 => Some(StandardEra::Cobol65),
            Self::Cobol68 => Some(StandardEra::Cobol68),
            Self::Cobol74 => Some(StandardEra::Cobol74),
            Self::Cobol85 => Some(StandardEra::Cobol85),
            Self::Cobol2002 => Some(StandardEra::Cobol2002),
            Self::Cobol2014 => Some(StandardEra::Cobol2014),
            Self::Cobol2023 => Some(StandardEra::Cobol2023),
            Self::Default
            | Self::Ibm
            | Self::MicroFocus
            | Self::Gnu
            | Self::Bs2000
            | Self::Acu
            | Self::XOpen => None,
        }
    }

    /// Returns the canonical manifest token for this dialect.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Cobol60 => "cobol60",
            Self::Cobol61 => "cobol61",
            Self::Cobol61Extended => "cobol61ext",
            Self::Cobol65 => "cobol65",
            Self::Cobol68 => "cobol68",
            Self::Cobol74 => "cobol74",
            Self::Cobol85 => "cobol85",
            Self::Cobol2002 => "cobol2002",
            Self::Cobol2014 => "cobol2014",
            Self::Cobol2023 => "cobol2023",
            Self::Ibm => "ibm",
            Self::MicroFocus => "mf",
            Self::Gnu => "gnu",
            Self::Bs2000 => "bs2000",
            Self::Acu => "acu",
            Self::XOpen => "xopen",
        }
    }

    /// Returns the human-readable standard or vendor prose label for diagnostics.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Default | Self::Gnu => "GnuCOBOL",
            Self::Cobol60 => "COBOL-60",
            Self::Cobol61 => "COBOL-61",
            Self::Cobol61Extended => "COBOL-61 Extended",
            Self::Cobol65 => "COBOL-65",
            Self::Cobol68 => "COBOL-68",
            Self::Cobol74 => "COBOL-74",
            Self::Cobol85 => "COBOL 85",
            Self::Cobol2002 => "COBOL 2002",
            Self::Cobol2014 => "COBOL 2014",
            Self::Cobol2023 => "COBOL 2023",
            Self::Ibm => "IBM COBOL",
            Self::MicroFocus => "Micro Focus COBOL",
            Self::Bs2000 => "BS2000 COBOL",
            Self::Acu => "ACUCOBOL-GT",
            Self::XOpen => "X/Open COBOL",
        }
    }

    /// Parses a [`Dialect`] from a CLI `-std=` / `-dialect` value or manifest token.
    ///
    /// # Arguments
    ///
    /// * `name` - Dialect identifier passed on CLI or stored in a manifest.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] when `name` is not a recognized dialect.
    pub fn from_cli_name(name: &str) -> Result<Self> {
        match name {
            "default" => Ok(Self::Default),
            "cobol60" | "cobol-60" => Ok(Self::Cobol60),
            "cobol61" | "cobol-61" => Ok(Self::Cobol61),
            "cobol61ext" | "cobol-61-ext" | "cobol61-extended" | "cobol-61-extended" => {
                Ok(Self::Cobol61Extended)
            }
            "cobol65" | "cobol-65" => Ok(Self::Cobol65),
            "cobol68" | "cobol-68" => Ok(Self::Cobol68),
            "cobol74" | "cobol-74" => Ok(Self::Cobol74),
            "cobol85" | "cobol-85" => Ok(Self::Cobol85),
            "cobol2002" | "cobol-2002" => Ok(Self::Cobol2002),
            "cobol2014" | "cobol-2014" => Ok(Self::Cobol2014),
            "cobol2023" | "cobol-2023" | "iso" => Ok(Self::Cobol2023),
            "ibm" | "ibm-strict" | "mvs" | "mvs-strict" => Ok(Self::Ibm),
            "mf" | "mf-strict" | "gcos" | "gcos-strict" | "realia" | "realia-strict" => {
                Ok(Self::MicroFocus)
            }
            "gnu" | "cobol-gnu" => Ok(Self::Gnu),
            "bs2000" | "bs2000-strict" => Ok(Self::Bs2000),
            "acu" | "acu-strict" => Ok(Self::Acu),
            "xopen" | "rm" | "rm-strict" => Ok(Self::XOpen),
            _ => Err(CoblangError::InvalidCli {
                message: format!("unsupported dialect `{name}`"),
            }),
        }
    }
}

/// Chronologically ordered formal COBOL standard era (`1960` through `2023`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StandardEra {
    /// CODASYL April 1960 initial COBOL specification (`1960`).
    Cobol60 = 1960,
    /// CODASYL 1961 revised COBOL specification (`1961`).
    Cobol61 = 1961,
    /// CODASYL 1962 COBOL-61 Extended (`SORT` & `REPORT WRITER`, `1962`).
    Cobol61Extended = 1962,
    /// CODASYL 1965 edition (`OCCURS ... INDEXED BY`, `SEARCH`, mass storage, `1965`).
    Cobol65 = 1965,
    /// ANS X3.23-1968 USA Standard COBOL (`COPY`, inter-program `CALL`, `1968`).
    Cobol68 = 1968,
    /// ANS X3.23-1974 / ISO 1989:1978 (`INSPECT`, `STRING`, `UNSTRING`, `MERGE`, `ISAM`, `1974`).
    Cobol74 = 1974,
    /// ANS X3.23-1985 / ISO 1989:1985 + 1989 Intrinsic Functions (`END-*`, `EVALUATE`, `INITIALIZE`, `1985`).
    Cobol85 = 1985,
    /// ISO/IEC 1989:2002 (`FREE` format, OO, `NATIONAL`, `ALLOCATE`, `EC-*`, CDF, UDFs, `2002`).
    Cobol2002 = 2002,
    /// ISO/IEC 1989:2014 (`FLOAT-DECIMAL-16`/`34`, `VALIDATE`, `TYPEDEF`, `2014`).
    Cobol2014 = 2014,
    /// ISO/IEC 1989:2023 (`PIC U` UTF-8, `XML`/`JSON`, 8 rounding modes, `CONTINUE AFTER`, `COMMIT`/`ROLLBACK`, `2023`).
    Cobol2023 = 2023,
}

impl StandardEra {
    /// Complete ordered slice of all ten formal [`StandardEra`] milestones (`1960`..=`2023`).
    pub const ALL: &'static [Self] = &[
        Self::Cobol60,
        Self::Cobol61,
        Self::Cobol61Extended,
        Self::Cobol65,
        Self::Cobol68,
        Self::Cobol74,
        Self::Cobol85,
        Self::Cobol2002,
        Self::Cobol2014,
        Self::Cobol2023,
    ];

    /// Returns the 4-digit specification publication year (`1960`..=`2023`).
    #[must_use]
    pub const fn publication_year(self) -> u16 {
        self as u16
    }

    /// Converts this [`StandardEra`] back into its corresponding [`Dialect`] variant.
    #[must_use]
    pub const fn to_dialect(self) -> Dialect {
        match self {
            Self::Cobol60 => Dialect::Cobol60,
            Self::Cobol61 => Dialect::Cobol61,
            Self::Cobol61Extended => Dialect::Cobol61Extended,
            Self::Cobol65 => Dialect::Cobol65,
            Self::Cobol68 => Dialect::Cobol68,
            Self::Cobol74 => Dialect::Cobol74,
            Self::Cobol85 => Dialect::Cobol85,
            Self::Cobol2002 => Dialect::Cobol2002,
            Self::Cobol2014 => Dialect::Cobol2014,
            Self::Cobol2023 => Dialect::Cobol2023,
        }
    }
}

/// Host or target environment capability required to execute a test case.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Capability {
    /// Host supports building and loading shared libraries (`.dylib` / `.so`).
    SharedLibraries,
    /// Host provides a working C compiler (`clang` / `cc`) for companion `.c` sources.
    CCompiler,
    /// Host provides standard POSIX filesystem & process semantics.
    PosixTools,
    /// Target byte order is big-endian.
    BigEndian,
    /// Target byte order is little-endian.
    LittleEndian,
    /// Target supports native 128-bit integer arithmetic (`__int128`).
    Int128,
    /// Runtime environment supports indexed ISAM files.
    Isam,
    /// Runtime environment supports XML parsing/generation.
    Xml,
    /// Runtime environment supports JSON parsing/generation.
    Json,
    /// Interactive terminal / PTY harness available for `SCREEN SECTION` TUI tests.
    CursesPty,
    /// Host `iconv` supports converting to/from the named character set (e.g., `CP1140`).
    IconvCodepage(String),
}

impl Capability {
    /// Converts this [`Capability`] into a canonical manifest token.
    #[must_use]
    pub fn to_token(&self) -> String {
        match self {
            Self::SharedLibraries => String::from("shared-libs"),
            Self::CCompiler => String::from("c-compiler"),
            Self::PosixTools => String::from("posix"),
            Self::BigEndian => String::from("big-endian"),
            Self::LittleEndian => String::from("little-endian"),
            Self::Int128 => String::from("int128"),
            Self::Isam => String::from("isam"),
            Self::Xml => String::from("xml"),
            Self::Json => String::from("json"),
            Self::CursesPty => String::from("curses-pty"),
            Self::IconvCodepage(cp) => format!("iconv:{cp}"),
        }
    }

    /// Parses a [`Capability`] from its canonical manifest token.
    ///
    /// # Arguments
    ///
    /// * `token` - Capability token string.
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        match token {
            "shared-libs" => Ok(Self::SharedLibraries),
            "c-compiler" => Ok(Self::CCompiler),
            "posix" => Ok(Self::PosixTools),
            "big-endian" => Ok(Self::BigEndian),
            "little-endian" => Ok(Self::LittleEndian),
            "int128" => Ok(Self::Int128),
            "isam" => Ok(Self::Isam),
            "xml" => Ok(Self::Xml),
            "json" => Ok(Self::Json),
            "curses-pty" => Ok(Self::CursesPty),
            _ => {
                if let Some(cp) = token.strip_prefix("iconv:")
                    && !cp.is_empty()
                {
                    return Ok(Self::IconvCodepage(String::from(cp)));
                }
                Err(CoblangError::ManifestFormat {
                    line: crate::span::LineNumber::from_one_based_clamped(line),
                    message: format!("unknown capability `{token}`"),
                })
            }
        }
    }
}

/// Compiler capability and language-feature taxonomy tag used to sequence frontend milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FeatureTag {
    /// Source preprocessing (`fixed-form`, `free-form`, `COPY`, `REPLACE`, CDF directives).
    StagePreprocess,
    /// Syntax & semantic validation only (`-fsyntax-only` without codegen).
    StageParseSema,
    /// `PIC X` / `PIC A` alphanumeric & alphabetic items.
    TypeAlphanumeric,
    /// `USAGE DISPLAY` zoned decimal items.
    TypeNumericDisplay,
    /// Numeric-edited and alphanumeric-edited `PICTURE` items.
    TypeNumericEdited,
    /// `BINARY` / `COMP` / `COMP-4` / `COMP-5` binary integers.
    TypeBinaryComp5,
    /// `PACKED-DECIMAL` / `COMP-3` / `COMP-6` packed decimals.
    TypePackedComp3,
    /// `COMP-1` / `COMP-2` / `FLOAT-*` floating-point items.
    TypeFloat,
    /// `USAGE POINTER` and `PROGRAM-POINTER` items.
    TypePointer,
    /// `NATIONAL` (`UTF-16`) and `UTF-8` items/literals.
    TypeNationalUtf8,
    /// Extended 37-digit / 128-bit decimal precision.
    TypeDecimal128,
    /// Level-88 condition names (`VALUE`, `THRU`, `WHEN SET TO FALSE`).
    FeatureLevel88,
    /// `REDEFINES` and level-66 `RENAMES`.
    FeatureRedefinesRenames,
    /// Fixed `OCCURS` and `OCCURS DEPENDING ON` tables.
    FeatureOccursOdo,
    /// Reference modification `var(offset:length)`.
    FeatureRefmod,
    /// Arithmetic verbs (`ADD`, `SUBTRACT`, `MULTIPLY`, `DIVIDE`, `COMPUTE`, `ROUNDED`).
    FeatureArith,
    /// `MOVE` and `INITIALIZE` semantics.
    FeatureMoveInit,
    /// `STRING`, `UNSTRING`, `INSPECT`, and `TRANSFORM`.
    FeatureStringInspect,
    /// `PERFORM`, `EVALUATE`, `IF`, `GO TO`, and `ALTER`.
    FeaturePerformEvalIf,
    /// `SEARCH`, `SEARCH ALL`, and table `SORT`.
    FeatureSearchSortTable,
    /// `CALL`, `CANCEL`, `ENTRY`, and `LINKAGE SECTION`.
    FeatureCallSubprog,
    /// Nested programs, `GLOBAL`, and `EXTERNAL` sharing.
    FeatureNestedGlobalExternal,
    /// Dynamic memory (`ALLOCATE`, `FREE`, `BASED`).
    FeatureAllocateBased,
    /// `DECLARATIVES`, `USE`, and `EC-*` runtime exception handling.
    FeatureDeclarativesExceptions,
    /// Intrinsic `FUNCTION` library.
    FeatureIntrinsics,
    /// User-Defined Functions (`FUNCTION-ID`).
    FeatureUdf,
    /// `SEQUENTIAL` and `LINE SEQUENTIAL` file I/O.
    FeatureFileSeq,
    /// `RELATIVE` file I/O.
    FeatureFileRel,
    /// `INDEXED` (ISAM) file I/O.
    FeatureFileIdx,
    /// `SORT` and `MERGE` file pipelines.
    FeatureSortMerge,
    /// `REPORT SECTION` Report Writer module.
    FeatureReportWriter,
    /// `SCREEN SECTION` terminal UI handling.
    FeatureScreen,
    /// `XML GENERATE/PARSE` and `JSON GENERATE/PARSE`.
    FeatureXmlJson,
    /// Object-Oriented COBOL (`CLASS-ID`, `METHOD-ID`, `INVOKE`).
    FeatureOo,
    /// Companion C ABI interoperability and `CBL_*` / `C$*` routines.
    FeatureCInterop,
    /// EBCDIC character set and collating sequence support.
    FeatureEbcdic,
    /// CODASYL COBOL-60 standard dialect profile (`dialect:cobol60`).
    DialectCobol60,
    /// CODASYL COBOL-61 standard dialect profile (`dialect:cobol61`).
    DialectCobol61,
    /// CODASYL COBOL-61 Extended standard dialect profile (`dialect:cobol61ext`).
    DialectCobol61Extended,
    /// CODASYL COBOL-65 standard dialect profile (`dialect:cobol65`).
    DialectCobol65,
    /// ANS X3.23-1968 COBOL-68 standard dialect profile (`dialect:cobol68`).
    DialectCobol68,
    /// ANS X3.23-1974 COBOL-74 standard dialect profile (`dialect:cobol74`).
    DialectCobol74,
    /// ANS/ISO COBOL-85 standard dialect profile (`dialect:iso85`).
    DialectIso85,
    /// ISO COBOL 2002 standard dialect profile (`dialect:iso2002`).
    DialectIso2002,
    /// ISO COBOL 2014 standard dialect profile (`dialect:iso2014`).
    DialectIso2014,
    /// ISO COBOL 2023 standard dialect profile (`dialect:iso2023`).
    DialectIso2023,
    /// IBM Enterprise COBOL vendor dialect (`dialect:ibm`).
    DialectIbm,
    /// Micro Focus COBOL vendor dialect (`dialect:mf`).
    DialectMf,
    /// `GnuCOBOL` extended dialect (`dialect:gnucobol`).
    DialectGnucobol,
}

impl FeatureTag {
    /// Ordered slice of all defined [`FeatureTag`] variants.
    pub const ALL: &'static [Self] = &[
        Self::StagePreprocess,
        Self::StageParseSema,
        Self::TypeAlphanumeric,
        Self::TypeNumericDisplay,
        Self::TypeNumericEdited,
        Self::TypeBinaryComp5,
        Self::TypePackedComp3,
        Self::TypeFloat,
        Self::TypePointer,
        Self::TypeNationalUtf8,
        Self::TypeDecimal128,
        Self::FeatureLevel88,
        Self::FeatureRedefinesRenames,
        Self::FeatureOccursOdo,
        Self::FeatureRefmod,
        Self::FeatureArith,
        Self::FeatureMoveInit,
        Self::FeatureStringInspect,
        Self::FeaturePerformEvalIf,
        Self::FeatureSearchSortTable,
        Self::FeatureCallSubprog,
        Self::FeatureNestedGlobalExternal,
        Self::FeatureAllocateBased,
        Self::FeatureDeclarativesExceptions,
        Self::FeatureIntrinsics,
        Self::FeatureUdf,
        Self::FeatureFileSeq,
        Self::FeatureFileRel,
        Self::FeatureFileIdx,
        Self::FeatureSortMerge,
        Self::FeatureReportWriter,
        Self::FeatureScreen,
        Self::FeatureXmlJson,
        Self::FeatureOo,
        Self::FeatureCInterop,
        Self::FeatureEbcdic,
        Self::DialectCobol60,
        Self::DialectCobol61,
        Self::DialectCobol61Extended,
        Self::DialectCobol65,
        Self::DialectCobol68,
        Self::DialectCobol74,
        Self::DialectIso85,
        Self::DialectIso2002,
        Self::DialectIso2014,
        Self::DialectIso2023,
        Self::DialectIbm,
        Self::DialectMf,
        Self::DialectGnucobol,
    ];

    /// Returns the canonical taxonomy tag string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StagePreprocess => "stage:preprocess",
            Self::StageParseSema => "stage:parse-sema",
            Self::TypeAlphanumeric => "type:alphanumeric",
            Self::TypeNumericDisplay => "type:numeric-display",
            Self::TypeNumericEdited => "type:numeric-edited",
            Self::TypeBinaryComp5 => "type:binary-comp5",
            Self::TypePackedComp3 => "type:packed-comp3",
            Self::TypeFloat => "type:float",
            Self::TypePointer => "type:pointer",
            Self::TypeNationalUtf8 => "type:national-utf8",
            Self::TypeDecimal128 => "type:128bit-decimal",
            Self::FeatureLevel88 => "feature:level-88",
            Self::FeatureRedefinesRenames => "feature:redefines-renames",
            Self::FeatureOccursOdo => "feature:occurs-odo",
            Self::FeatureRefmod => "feature:refmod",
            Self::FeatureArith => "feature:arith",
            Self::FeatureMoveInit => "feature:move-init",
            Self::FeatureStringInspect => "feature:string-inspect",
            Self::FeaturePerformEvalIf => "feature:perform-eval-if",
            Self::FeatureSearchSortTable => "feature:search-sort-table",
            Self::FeatureCallSubprog => "feature:call-subprog",
            Self::FeatureNestedGlobalExternal => "feature:nested-global-external",
            Self::FeatureAllocateBased => "feature:allocate-based",
            Self::FeatureDeclarativesExceptions => "feature:declaratives-exceptions",
            Self::FeatureIntrinsics => "feature:intrinsics",
            Self::FeatureUdf => "feature:udf",
            Self::FeatureFileSeq => "feature:file-seq",
            Self::FeatureFileRel => "feature:file-rel",
            Self::FeatureFileIdx => "feature:file-idx",
            Self::FeatureSortMerge => "feature:sort-merge",
            Self::FeatureReportWriter => "feature:report-writer",
            Self::FeatureScreen => "feature:screen",
            Self::FeatureXmlJson => "feature:xml-json",
            Self::FeatureOo => "feature:oo",
            Self::FeatureCInterop => "feature:c-interop",
            Self::FeatureEbcdic => "feature:ebcdic",
            Self::DialectCobol60 => "dialect:cobol60",
            Self::DialectCobol61 => "dialect:cobol61",
            Self::DialectCobol61Extended => "dialect:cobol61ext",
            Self::DialectCobol65 => "dialect:cobol65",
            Self::DialectCobol68 => "dialect:cobol68",
            Self::DialectCobol74 => "dialect:cobol74",
            Self::DialectIso85 => "dialect:iso85",
            Self::DialectIso2002 => "dialect:iso2002",
            Self::DialectIso2014 => "dialect:iso2014",
            Self::DialectIso2023 => "dialect:iso2023",
            Self::DialectIbm => "dialect:ibm",
            Self::DialectMf => "dialect:mf",
            Self::DialectGnucobol => "dialect:gnucobol",
        }
    }

    /// Parses a [`FeatureTag`] from its canonical taxonomy string.
    ///
    /// # Arguments
    ///
    /// * `token` - Taxonomy label such as `"feature:level-88"`.
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        for candidate in Self::ALL {
            if candidate.as_str() == token {
                return Ok(*candidate);
            }
        }
        Err(CoblangError::ManifestFormat {
            line: crate::span::LineNumber::from_one_based_clamped(line),
            message: format!("unknown feature tag `{token}`"),
        })
    }
}

/// Thirteen standard validation modules of the NIST CCVS-85 (COBOL-85) test suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NistModule {
    /// `NC` — Nucleus.
    Nc,
    /// `SM` — Source Text Manipulation (`COPY`, `REPLACE`).
    Sm,
    /// `IC` — Inter-Program Communication (`CALL`, `CANCEL`).
    Ic,
    /// `SQ` — Sequential I-O.
    Sq,
    /// `RL` — Relative I-O.
    Rl,
    /// `IX` — Indexed I-O.
    Ix,
    /// `ST` — Sort-Merge.
    St,
    /// `SG` — Segmentation.
    Sg,
    /// `OB` — Obsolete Language Elements.
    Ob,
    /// `IF` — Intrinsic Functions.
    If,
    /// `RW` — Report Writer.
    Rw,
    /// `DB` — Debug Module.
    Db,
    /// `CM` — Communications Module.
    Cm,
}

impl NistModule {
    /// Ordered slice of all 13 NIST CCVS-85 modules.
    pub const ALL: &'static [Self] = &[
        Self::Nc,
        Self::Sm,
        Self::Ic,
        Self::Sq,
        Self::Rl,
        Self::Ix,
        Self::St,
        Self::Sg,
        Self::Ob,
        Self::If,
        Self::Rw,
        Self::Db,
        Self::Cm,
    ];

    /// Returns the uppercase two-letter NIST module code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Nc => "NC",
            Self::Sm => "SM",
            Self::Ic => "IC",
            Self::Sq => "SQ",
            Self::Rl => "RL",
            Self::Ix => "IX",
            Self::St => "ST",
            Self::Sg => "SG",
            Self::Ob => "OB",
            Self::If => "IF",
            Self::Rw => "RW",
            Self::Db => "DB",
            Self::Cm => "CM",
        }
    }

    /// Parses a [`NistModule`] from its two-letter uppercase code.
    ///
    /// # Arguments
    ///
    /// * `code` - Two-letter NIST module identifier (e.g., `"NC"`).
    /// * `line` - Line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ImportParse`] if `code` is not one of the 13 NIST modules.
    pub fn from_code(code: &str, line: usize) -> Result<Self> {
        for m in Self::ALL {
            if m.code() == code {
                return Ok(*m);
            }
        }
        Err(CoblangError::ImportParse {
            source_file: std::path::PathBuf::from("newcob.val"),
            line: crate::span::LineNumber::from_one_based_clamped(line),
            message: format!("unknown NIST CCVS-85 module `{code}`"),
        })
    }
}
