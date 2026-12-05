//! Strongly-typed compiler modes, dialects, capabilities, and taxonomy tags for `coblang`.

use crate::error::{CoblangError, Result};

/// Compilation pipeline stage requested from the COBOL driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompilationMode {
    /// Preprocess `COPY` / `REPLACE` / CDF directives only (`-E`).
    PreprocessOnly,
    /// Lex, parse, and validate semantics without code generation (`-fsyntax-only`).
    SyntaxOnly,
    /// Emit target assembly text (`-S`).
    EmitAssembly,
    /// Emit textual LLVM IR (`-emit-llvm`).
    EmitLlvmIr,
    /// Compile to a relocatable native object file (`-c`).
    CompileObject,
    /// Compile to a dynamically loadable COBOL module (`-m` / `-shared`).
    CompileModule,
    /// Compile and link a standalone native executable (`-x` or default driver action).
    BuildExecutable,
}

impl CompilationMode {
    /// Returns the canonical manifest token for this compilation mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreprocessOnly => "preprocess",
            Self::SyntaxOnly => "syntax-only",
            Self::EmitAssembly => "emit-asm",
            Self::EmitLlvmIr => "emit-llvm",
            Self::CompileObject => "compile-object",
            Self::CompileModule => "compile-module",
            Self::BuildExecutable => "build-exe",
        }
    }

    /// Parses a [`CompilationMode`] from its canonical manifest token.
    ///
    /// # Arguments
    ///
    /// * `token` - Canonical string token representing the compilation mode.
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        match token {
            "preprocess" => Ok(Self::PreprocessOnly),
            "syntax-only" => Ok(Self::SyntaxOnly),
            "emit-asm" => Ok(Self::EmitAssembly),
            "emit-llvm" => Ok(Self::EmitLlvmIr),
            "compile-object" => Ok(Self::CompileObject),
            "compile-module" => Ok(Self::CompileModule),
            "build-exe" => Ok(Self::BuildExecutable),
            _ => Err(CoblangError::ManifestFormat {
                line,
                message: format!("unknown compilation mode `{token}`"),
            }),
        }
    }
}

/// COBOL source reference format layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceFormat {
    /// Infer format from directives (`>>SOURCE FORMAT`) or default dialect convention.
    Auto,
    /// Traditional 80-column fixed reference format (`-fixed` / `-ffixed-form`).
    Fixed,
    /// Modern free-form layout (`-free` / `-ffree-form` / `-F`).
    Free,
}

impl SourceFormat {
    /// Returns the canonical manifest token for this source format.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fixed => "fixed",
            Self::Free => "free",
        }
    }

    /// Parses a [`SourceFormat`] from its canonical manifest token.
    ///
    /// # Arguments
    ///
    /// * `token` - Canonical string token representing the source format.
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        match token {
            "auto" => Ok(Self::Auto),
            "fixed" => Ok(Self::Fixed),
            "free" => Ok(Self::Free),
            _ => Err(CoblangError::ManifestFormat {
                line,
                message: format!("unknown source format `{token}`"),
            }),
        }
    }
}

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
        self.is_cobol85_or_earlier()
            || matches!(self, Self::Cobol2002 | Self::Cobol2014 | Self::Cobol2023)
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

/// Optimization level requested for code generation and torture testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptimizationLevel {
    /// No optimization (`-O0`).
    O0,
    /// Basic optimization (`-O` / `-O1`).
    O1,
    /// Standard optimization (`-O2`).
    O2,
    /// Aggressive optimization including loop transformations (`-O3`).
    O3,
    /// Optimize for code size (`-Os`).
    Os,
}

impl OptimizationLevel {
    /// Returns the CLI flag string (`-O0`, `-O1`, `-O2`, `-O3`, `-Os`) for this level.
    #[must_use]
    pub const fn as_flag(self) -> &'static str {
        match self {
            Self::O0 => "-O0",
            Self::O1 => "-O1",
            Self::O2 => "-O2",
            Self::O3 => "-O3",
            Self::Os => "-Os",
        }
    }

    /// Parses an [`OptimizationLevel`] from its canonical flag representation.
    ///
    /// # Arguments
    ///
    /// * `flag` - Optimization flag string such as `"-O0"` or `"-Os"`.
    /// * `line` - Manifest line number used for error reporting (`0` for CLI parsing).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `flag` is unrecognized.
    pub fn parse_flag(flag: &str, line: usize) -> Result<Self> {
        match flag {
            "-O0" => Ok(Self::O0),
            "-O" | "-O1" => Ok(Self::O1),
            "-O2" => Ok(Self::O2),
            "-O3" | "-Ofast" => Ok(Self::O3),
            "-Os" | "-Oz" => Ok(Self::Os),
            _ => Err(CoblangError::ManifestFormat {
                line,
                message: format!("unknown optimization flag `{flag}`"),
            }),
        }
    }
}

/// Internal runtime character set configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TextEncoding {
    /// Standard ASCII / UTF-8 execution character set.
    Ascii,
    /// Internal EBCDIC character set (`-finternal-ebcdic`).
    Ebcdic,
    /// Explicit `iconv` codepage name (e.g., `CP1140`).
    Codepage(String),
}

impl TextEncoding {
    /// Encodes this [`TextEncoding`] as a single manifest token.
    #[must_use]
    pub fn to_token(&self) -> String {
        match self {
            Self::Ascii => String::from("ascii"),
            Self::Ebcdic => String::from("ebcdic"),
            Self::Codepage(cp) => format!("codepage:{cp}"),
        }
    }

    /// Parses a [`TextEncoding`] from a manifest token produced by [`Self::to_token`].
    ///
    /// # Arguments
    ///
    /// * `token` - Encoded token (`"ascii"`, `"ebcdic"`, or `"codepage:<NAME>"`).
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is malformed.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        if token == "ascii" {
            return Ok(Self::Ascii);
        }
        if token == "ebcdic" {
            return Ok(Self::Ebcdic);
        }
        if let Some(cp) = token.strip_prefix("codepage:")
            && !cp.is_empty()
        {
            return Ok(Self::Codepage(String::from(cp)));
        }
        Err(CoblangError::ManifestFormat {
            line,
            message: format!("unknown text encoding `{token}`"),
        })
    }
}

/// CLI personality invoked on the scaffold or oracle driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverFlavor {
    /// Native `coblang` LLVM COBOL frontend CLI.
    Coblang,
    /// `GnuCOBOL` `cobc` compatibility shim.
    Cobc,
    /// `GnuCOBOL` `cobcrun` dynamic module runner shim.
    Cobcrun,
    /// GCC COBOL `gcobol` compatibility shim.
    Gcobol,
}

/// Top-level test suite namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SuiteId {
    /// Internal self-test canary suite verifying the runner and shims.
    Canary,
    /// Ported GCC COBOL (`cobol.dg` + `libgcobol`) suite.
    Gcobol,
    /// Ported `GnuCOBOL` Autotest (`tests/testsuite.src/*.at`) suite.
    GnuCobol,
    /// Ported NIST CCVS-85 (`newcob.val`) standard conformance suite.
    Nist85,
}

impl SuiteId {
    /// Returns the canonical lowercase suite identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Canary => "canary",
            Self::Gcobol => "gcobol",
            Self::GnuCobol => "gnucobol",
            Self::Nist85 => "nist85",
        }
    }

    /// Parses a [`SuiteId`] from its canonical lowercase string.
    ///
    /// # Arguments
    ///
    /// * `token` - Suite name (`"canary"`, `"gcobol"`, `"gnucobol"`, `"nist85"`).
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        match token {
            "canary" => Ok(Self::Canary),
            "gcobol" => Ok(Self::Gcobol),
            "gnucobol" => Ok(Self::GnuCobol),
            "nist85" => Ok(Self::Nist85),
            _ => Err(CoblangError::ManifestFormat {
                line,
                message: format!("unknown suite `{token}`"),
            }),
        }
    }
}

/// Diagnostic severity level asserted by compile-time tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    /// Hard compilation error (`dg-error` / `error:`).
    Error,
    /// Compiler warning (`dg-warning` / `warning:`).
    Warning,
    /// Informational compiler note (`dg-message` / `note:`).
    Note,
}

impl DiagnosticSeverity {
    /// Returns the canonical lowercase label for this severity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }

    /// Parses a [`DiagnosticSeverity`] from its canonical lowercase label.
    ///
    /// # Arguments
    ///
    /// * `token` - Severity label (`"error"`, `"warning"`, `"note"`).
    /// * `line` - Manifest line number used for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        match token {
            "error" => Ok(Self::Error),
            "warning" => Ok(Self::Warning),
            "note" => Ok(Self::Note),
            _ => Err(CoblangError::ManifestFormat {
                line,
                message: format!("unknown diagnostic severity `{token}`"),
            }),
        }
    }
}

/// Final classified outcome of executing a test case against expectations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TestOutcome {
    /// Test succeeded as expected.
    Pass,
    /// Test failed unexpectedly (regression, assertion mismatch, timeout, or crash).
    Fail,
    /// Test failed as expected (`xfail` or unimplemented scaffold feature).
    XFail,
    /// Test marked `xfail` unexpectedly succeeded (triggers ratchet update prompt).
    XPass,
    /// Test skipped due to host capability predicate or explicit skip rule.
    Skip,
}

impl TestOutcome {
    /// Returns the standard uppercase `lit` / `DejaGnu` status code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::XFail => "XFAIL",
            Self::XPass => "XPASS",
            Self::Skip => "SKIP",
        }
    }

    /// Parses a [`TestOutcome`] from its uppercase status token.
    ///
    /// # Arguments
    ///
    /// * `token` - Status string (`"PASS"`, `"FAIL"`, `"XFAIL"`, `"XPASS"`, `"SKIP"`).
    /// * `line` - Line number in the expectation file for error reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ManifestFormat`] if `token` is unrecognized.
    pub fn parse_token(token: &str, line: usize) -> Result<Self> {
        match token {
            "PASS" => Ok(Self::Pass),
            "FAIL" => Ok(Self::Fail),
            "XFAIL" => Ok(Self::XFail),
            "XPASS" => Ok(Self::XPass),
            "SKIP" => Ok(Self::Skip),
            _ => Err(CoblangError::ManifestFormat {
                line,
                message: format!("unknown test outcome `{token}`"),
            }),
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
                    line,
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
            line,
            message: format!("unknown feature tag `{token}`"),
        })
    }
}

/// Twelve standard validation modules of the NIST CCVS-85 (COBOL-85) test suite.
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
}

impl NistModule {
    /// Ordered slice of all 12 NIST CCVS-85 modules.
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
    /// Returns [`CoblangError::ImportParse`] if `code` is not one of the 12 NIST modules.
    pub fn from_code(code: &str, line: usize) -> Result<Self> {
        for m in Self::ALL {
            if m.code() == code {
                return Ok(*m);
            }
        }
        Err(CoblangError::ImportParse {
            source_file: String::from("newcob.val"),
            line,
            message: format!("unknown NIST CCVS-85 module `{code}`"),
        })
    }
}

/// Supported major LLVM and MLIR toolchain versions (`20` and `23`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlvmToolchainVersion {
    /// LLVM 20 + MLIR 20 (`20.x.y`).
    V20,
    /// LLVM 23 + MLIR 23 (`23.x.y`).
    V23,
}

impl LlvmToolchainVersion {
    /// Ordered slice of all supported LLVM/MLIR major toolchain versions.
    pub const ALL: &'static [Self] = &[Self::V20, Self::V23];

    /// Returns the numeric major version (`20` or `23`).
    #[must_use]
    pub const fn major(self) -> u32 {
        match self {
            Self::V20 => 20,
            Self::V23 => 23,
        }
    }

    /// Returns the canonical major-version token (`"20"` or `"23"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V20 => "20",
            Self::V23 => "23",
        }
    }

    /// Returns the Cargo feature flag selecting this toolchain (`"llvm-20"` or `"llvm-23"`).
    #[must_use]
    pub const fn feature_flag(self) -> &'static str {
        match self {
            Self::V20 => "llvm-20",
            Self::V23 => "llvm-23",
        }
    }

    /// Returns the `MLIR_SYS_*_PREFIX` environment variable name for this toolchain.
    #[must_use]
    pub const fn mlir_prefix_env_var(self) -> &'static str {
        match self {
            Self::V20 => "MLIR_SYS_200_PREFIX",
            Self::V23 => "MLIR_SYS_230_PREFIX",
        }
    }

    /// Returns the `LLVM_SYS_*_PREFIX` environment variable name for this toolchain.
    #[must_use]
    pub const fn llvm_prefix_env_var(self) -> &'static str {
        match self {
            Self::V20 => "LLVM_SYS_201_PREFIX",
            Self::V23 => "LLVM_SYS_231_PREFIX",
        }
    }

    /// Returns the `TABLEGEN_*_PREFIX` environment variable name for this toolchain.
    #[must_use]
    pub const fn tablegen_prefix_env_var(self) -> &'static str {
        match self {
            Self::V20 => "TABLEGEN_200_PREFIX",
            Self::V23 => "TABLEGEN_230_PREFIX",
        }
    }

    /// Returns the `func.func` attribute dictionary key that `--convert-func-to-llvm` forwards to
    /// `llvm.func` `passthrough` attributes (`"passthrough"` in MLIR 20, `"llvm.passthrough"` in MLIR 23).
    #[must_use]
    pub const fn func_passthrough_attr_key(self) -> &'static str {
        match self {
            Self::V20 => "passthrough",
            Self::V23 => "llvm.passthrough",
        }
    }

    /// Returns the bracketed CLI `--version` tag (`"[MLIR/LLVM 20]"` or `"[MLIR/LLVM 23]"`).
    #[must_use]
    pub const fn version_banner_tag(self) -> &'static str {
        match self {
            Self::V20 => "[MLIR/LLVM 20]",
            Self::V23 => "[MLIR/LLVM 23]",
        }
    }

    /// Returns the DWARF `DW_AT_producer` string emitted in `-g` `DICompileUnit` metadata.
    #[must_use]
    pub const fn dwarf_producer(self) -> &'static str {
        match self {
            Self::V20 => "coblang 0.0.1 [MLIR/LLVM 20]",
            Self::V23 => "coblang 0.0.1 [MLIR/LLVM 23]",
        }
    }

    /// Returns the parenthesized compiler descriptor used in `--info` output.
    #[must_use]
    pub const fn info_compiler_label(self) -> &'static str {
        match self {
            Self::V20 => "coblang MLIR/LLVM 20 COBOL compiler",
            Self::V23 => "coblang MLIR/LLVM 23 COBOL compiler",
        }
    }

    /// Returns the `backend` summary line emitted in `--info` output.
    #[must_use]
    pub const fn info_backend_line(self) -> &'static str {
        match self {
            Self::V20 => "  backend          : MLIR + LLVM 20 native codegen",
            Self::V23 => "  backend          : MLIR + LLVM 23 native codegen",
        }
    }

    /// Constructs an [`LlvmToolchainVersion`] from a numeric major version (`20` or `23`).
    ///
    /// # Arguments
    ///
    /// * `major` - Numeric LLVM/MLIR major version.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `major` is neither `20` nor `23`.
    pub fn from_major(major: u32) -> Result<Self> {
        match major {
            20 => Ok(Self::V20),
            23 => Ok(Self::V23),
            _ => Err(CoblangError::UnsupportedToolchain {
                requested: major.to_string(),
                reason: String::from("expected LLVM/MLIR major version 20 or 23"),
            }),
        }
    }

    /// Parses an [`LlvmToolchainVersion`] from `llvm-config --version` output (e.g. `"20.1.8"` or `"23.1.6"`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw version text emitted by `llvm-config --version`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `raw` does not start with a supported major version (`20.` or `23.`).
    pub fn parse_llvm_config_version(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let Some((major_part, _rest)) = trimmed.split_once('.') else {
            return Err(CoblangError::UnsupportedToolchain {
                requested: String::from(trimmed),
                reason: String::from(
                    "missing `.minor` component in `llvm-config --version` output",
                ),
            });
        };
        let Ok(major) = major_part.parse::<u32>() else {
            return Err(CoblangError::UnsupportedToolchain {
                requested: String::from(trimmed),
                reason: String::from("non-numeric major version in `llvm-config --version` output"),
            });
        };
        Self::from_major(major)
    }

    /// Parses a user-provided selector token (`"20"`, `"llvm-20"`, `"mlir-20"`, `"23"`, `"llvm-23"`, `"mlir-23"`).
    ///
    /// # Arguments
    ///
    /// * `token` - Toolchain selector string from `COBLANG_LLVM_VERSION` or CLI/build config.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `token` does not name `20` or `23`.
    pub fn parse_selector(token: &str) -> Result<Self> {
        let normalized = token.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "20" | "llvm-20" | "llvm20" | "mlir-20" | "mlir20" => Ok(Self::V20),
            "23" | "llvm-23" | "llvm23" | "mlir-23" | "mlir23" => Ok(Self::V23),
            _ => Err(CoblangError::UnsupportedToolchain {
                requested: String::from(token.trim()),
                reason: String::from(
                    "expected one of `20`, `llvm-20`, `mlir-20`, `23`, `llvm-23`, or `mlir-23`",
                ),
            }),
        }
    }
}

/// Canonical LLVM 20/23 New Pass Manager (`LLVMRunPasses`) middle-end optimization preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LlvmPassPipelinePreset {
    /// Skip middle-end IR passes at `-O0` for fast debug builds and 1:1 DWARF step fidelity.
    NoneO0,
    /// LLVM `"default<O1>"` pipeline.
    DefaultO1,
    /// LLVM `"default<O2>"` pipeline.
    DefaultO2,
    /// LLVM `"default<O3>"` pipeline with aggressive inlining, LICM, and loop/SLP vectorization.
    DefaultO3,
    /// LLVM size-optimized preset (`"default<O2>"` paired with `optsize` function attributes across LLVM 20 & 23).
    DefaultOs,
}

impl LlvmPassPipelinePreset {
    /// Maps a workspace [`OptimizationLevel`] to its corresponding [`LlvmPassPipelinePreset`].
    ///
    /// # Arguments
    ///
    /// * `opt` - Requested compiler optimization level.
    #[must_use]
    pub const fn from_opt_level(opt: OptimizationLevel) -> Self {
        match opt {
            OptimizationLevel::O0 => Self::NoneO0,
            OptimizationLevel::O1 => Self::DefaultO1,
            OptimizationLevel::O2 => Self::DefaultO2,
            OptimizationLevel::O3 => Self::DefaultO3,
            OptimizationLevel::Os => Self::DefaultOs,
        }
    }

    /// Returns the textual `PassBuilder` pipeline specification passed to `LLVMRunPasses`, or `None` at `-O0`.
    ///
    /// Upstream LLVM 23 removed `"default<Os>"` in favor of `"default<O2>"` paired with the `optsize`
    /// function attribute, which both LLVM 20 and LLVM 23 honor natively.
    #[must_use]
    pub const fn pipeline_str(self) -> Option<&'static str> {
        match self {
            Self::NoneO0 => None,
            Self::DefaultO1 => Some("default<O1>"),
            Self::DefaultO2 | Self::DefaultOs => Some("default<O2>"),
            Self::DefaultO3 => Some("default<O3>"),
        }
    }

    /// Returns `true` when defined functions in the module should receive LLVM's `optsize` attribute (`DefaultOs`).
    #[must_use]
    pub const fn requires_optsize_attr(self) -> bool {
        matches!(self, Self::DefaultOs)
    }
}

/// Whole-translation-unit symbol linkage scope for lowered COBOL `WORKING-STORAGE` and `LOCAL-STORAGE` globals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageLinkageScope {
    /// Single-program `-x` image with no external/dynamic aliasing; globals may use `LLVMInternalLinkage` (`GlobalOpt`/`SROA`).
    ModuleInternalSingleImage,
    /// Shared/relocatable module (`-c`/`-m`), `EXTERNAL` storage, or multi-program/CALL unit requiring external visibility.
    ExternallyVisibleShared,
}

impl StorageLinkageScope {
    /// Returns `true` when globals are private to a standalone executable translation unit (`ModuleInternalSingleImage`).
    #[must_use]
    pub const fn is_module_internal(self) -> bool {
        matches!(self, Self::ModuleInternalSingleImage)
    }
}

/// Operating-system family of a compilation or execution target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOsFamily {
    /// Linux ELF targets (`*-linux-*`).
    Linux,
    /// Apple Darwin Mach-O targets (`*-apple-darwin*` / `*-apple-macosx*`).
    MacOs,
    /// Microsoft Windows PE/COFF targets (`*-windows-*`).
    Windows,
    /// Other POSIX/Unix-like targets (`freebsd`, `openbsd`, `netbsd`, etc.).
    OtherUnix,
}

impl TargetOsFamily {
    /// Classifies the operating-system family of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string (e.g. `"x86_64-pc-windows-msvc"`).
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        let lower = triple.to_ascii_lowercase();
        if lower.contains("windows") {
            Self::Windows
        } else if lower.contains("apple-darwin") || lower.contains("apple-macosx") {
            Self::MacOs
        } else if lower.contains("linux") {
            Self::Linux
        } else {
            Self::OtherUnix
        }
    }

    /// Returns the default executable file extension (without leading dot) for this OS family.
    #[must_use]
    pub const fn default_exe_extension(self) -> &'static str {
        match self {
            Self::Windows => "exe",
            Self::Linux | Self::MacOs | Self::OtherUnix => "",
        }
    }

    /// Returns the default dynamically loadable COBOL module extension (without leading dot).
    #[must_use]
    pub const fn default_module_extension(self) -> &'static str {
        match self {
            Self::Windows => "dll",
            Self::MacOs => "dylib",
            Self::Linux | Self::OtherUnix => "so",
        }
    }

    /// Returns the default relocatable native object extension (without leading dot).
    #[must_use]
    pub const fn default_object_extension(self) -> &'static str {
        match self {
            Self::Windows => "obj",
            Self::Linux | Self::MacOs | Self::OtherUnix => "o",
        }
    }
}

/// Binary object container format of a target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetObjectFormat {
    /// Executable and Linkable Format (`ELF`, Linux/BSD).
    Elf,
    /// Mach Object format (`Mach-O`, macOS/iOS).
    MachO,
    /// Portable Executable / Common Object File Format (`PE/COFF`, Windows).
    Coff,
}

impl TargetObjectFormat {
    /// Derives the native object container format from a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        match TargetOsFamily::from_target_triple(triple) {
            TargetOsFamily::Windows => Self::Coff,
            TargetOsFamily::MacOs => Self::MachO,
            TargetOsFamily::Linux | TargetOsFamily::OtherUnix => Self::Elf,
        }
    }

    /// Returns `true` when this object format is Windows PE/COFF (`Coff`).
    #[must_use]
    pub const fn is_coff(self) -> bool {
        matches!(self, Self::Coff)
    }
}

/// CPU instruction-set architecture of a target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetArch {
    /// 64-bit x86 (`x86_64` / `amd64`).
    X86_64,
    /// 64-bit ARM (`aarch64` / `arm64`).
    Aarch64,
    /// Any other target architecture.
    Other,
}

impl TargetArch {
    /// Classifies the CPU architecture prefix of `triple`.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        let lower = triple.to_ascii_lowercase();
        if lower.starts_with("x86_64") || lower.starts_with("amd64") {
            Self::X86_64
        } else if lower.starts_with("aarch64") || lower.starts_with("arm64") {
            Self::Aarch64
        } else {
            Self::Other
        }
    }

    /// Returns the MSVC `link.exe` / `lld-link.exe` `/MACHINE:` flag for this architecture.
    #[must_use]
    pub const fn msvc_machine_flag(self) -> &'static str {
        match self {
            Self::X86_64 | Self::Other => "/MACHINE:X64",
            Self::Aarch64 => "/MACHINE:ARM64",
        }
    }
}

/// C integer/pointer data model (`LP64` vs Windows `LLP64`) governing `SIGNED-LONG` / `UNSIGNED-LONG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetDataModel {
    /// 64-bit `long` and 64-bit pointers (`8` bytes for `SIGNED-LONG`, standard on 64-bit Unix).
    Lp64,
    /// 32-bit `long` and 64-bit `long long`/pointers (`4` bytes for `SIGNED-LONG`, standard on 64-bit Windows MSVC).
    Llp64,
}

impl TargetDataModel {
    /// Selects the C data model corresponding to `triple`.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        match TargetOsFamily::from_target_triple(triple) {
            TargetOsFamily::Windows => Self::Llp64,
            TargetOsFamily::Linux | TargetOsFamily::MacOs | TargetOsFamily::OtherUnix => Self::Lp64,
        }
    }

    /// Returns the compile-time byte width of C `long` (`SIGNED-LONG` / `UNSIGNED-LONG` in COBOL).
    #[must_use]
    pub const fn c_long_byte_width(self) -> u8 {
        match self {
            Self::Lp64 => 8,
            Self::Llp64 => 4,
        }
    }
}

/// System linker command-line flavor used to produce executables and shared modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkerFlavor {
    /// POSIX/Unix C compiler driver (`cc`, `clang`, `gcc`).
    UnixCc,
    /// Microsoft Visual C++ linker (`link.exe`).
    MsvcLink,
    /// LLVM COFF linker (`lld-link.exe` / `lld-link`).
    LldLink,
}

impl LinkerFlavor {
    /// Returns `true` when this linker uses MSVC `/FLAG` command-line syntax (`MsvcLink` or `LldLink`).
    #[must_use]
    pub const fn is_msvc_style(self) -> bool {
        matches!(self, Self::MsvcLink | Self::LldLink)
    }
}

/// Host C compiler command-line flavor used for companion `.c` sources and runtime shims.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CCompilerFlavor {
    /// POSIX/GNU-style C compiler (`cc`, `clang`, `gcc`).
    PosixCc,
    /// Microsoft Visual C++ compiler (`cl.exe`).
    MsvcCl,
    /// LLVM MSVC-compatible C compiler driver (`clang-cl.exe` / `clang-cl`).
    ClangCl,
}

impl CCompilerFlavor {
    /// Returns `true` when this compiler accepts MSVC `/c`, `/MD`, `/Fo` flags (`MsvcCl` or `ClangCl`).
    #[must_use]
    pub const fn is_msvc_style(self) -> bool {
        matches!(self, Self::MsvcCl | Self::ClangCl)
    }
}

/// Runtime library linking strategy for `libcoblang_rt` / `coblang_rt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeLinkStrategy {
    /// Link against shared runtime (`coblang_rt.dll.lib` / `libcoblang_rt.{so,dylib}`) so `.exe` and `.dll` modules share run-unit state.
    DynamicRuntime,
    /// Link against static archive (`coblang_rt.lib` / `libcoblang_rt.a`) for standalone single-file executables (`-static`).
    StaticRuntime,
    /// Emit LLVM `ThinLTO` bitcode objects and link against bitcode runtime via `lld` / `lld-link` (`-flto=thin`).
    CrossLangThinLto,
}

/// MSVC C/C++ runtime library linkage mode (`/MD` vs `/MT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsvcCrtLinkage {
    /// Multi-threaded dynamic UCRT DLL (`/MD`, Rust default `-C target-feature=-crt-static`).
    DynamicMd,
    /// Multi-threaded static CRT (`/MT`, `-C target-feature=+crt-static`).
    StaticMt,
}

impl MsvcCrtLinkage {
    /// Returns the MSVC `cl.exe` / `clang-cl.exe` flag string (`"/MD"` or `"/MT"`).
    #[must_use]
    pub const fn cl_flag(self) -> &'static str {
        match self {
            Self::DynamicMd => "/MD",
            Self::StaticMt => "/MT",
        }
    }
}

/// Debug metadata format emitted into compiled LLVM modules and object files when `-g` is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugInfoFormat {
    /// Debug metadata emission disabled.
    None,
    /// Standard DWARF v4 debug info (`.debug_info`, default on ELF and Mach-O).
    DwarfV4,
    /// Microsoft `CodeView` debug info (`.debug$S` / `.debug$T` + `.pdb`, default on Windows PE/COFF).
    CodeViewPdb,
}

impl DebugInfoFormat {
    /// Returns the default active [`DebugInfoFormat`] when `-g` is passed for `object_format`.
    ///
    /// # Arguments
    ///
    /// * `object_format` - Target container format (`Elf`, `MachO`, or `Coff`).
    #[must_use]
    pub const fn default_for_object_format(object_format: TargetObjectFormat) -> Self {
        match object_format {
            TargetObjectFormat::Coff => Self::CodeViewPdb,
            TargetObjectFormat::Elf | TargetObjectFormat::MachO => Self::DwarfV4,
        }
    }

    /// Returns the human-readable format label used in [`CoblangError::DebugInfoEmission`].
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::DwarfV4 => "DWARF-v4",
            Self::CodeViewPdb => "CodeView-PDB",
        }
    }
}

/// Target CPU microarchitecture selector passed via `-march=` / `-mcpu=`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetCpuSpec {
    /// Use the curated target-triple baseline (`apple-m1` on macOS ARM64, `x86-64-v2` on Windows x64, `generic` elsewhere).
    BaselineForTriple,
    /// Probe the host CPU name and ISA feature bits via LLVM (`-march=native` / `-mcpu=native`).
    NativeHost,
    /// Explicit LLVM CPU model name (e.g. `"x86-64-v3"`, `"znver4"`, `"neoverse-n1"`).
    ExplicitCpu(String),
}

impl TargetCpuSpec {
    /// Parses a `-march=<val>` or `-mcpu=<val>` argument string into a [`TargetCpuSpec`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed CPU/architecture name supplied on the CLI.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is empty or contains interior NUL bytes.
    pub fn parse_cli_value(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid empty or NUL-containing CPU target `{raw}`"),
            });
        }
        if trimmed == "native" {
            Ok(Self::NativeHost)
        } else if trimmed == "baseline" || trimmed == "default" {
            Ok(Self::BaselineForTriple)
        } else {
            Ok(Self::ExplicitCpu(String::from(trimmed)))
        }
    }
}

/// Link-Time Optimization (`LTO`) mode requested on the compiler CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LtoMode {
    /// Standard per-unit native object emission without LTO.
    Disabled,
    /// Scalable parallel summary-driven `ThinLTO` (`-flto=thin`).
    Thin,
    /// Monolithic whole-program LTO (`-flto` / `-flto=full`).
    Fat,
}

impl LtoMode {
    /// Parses `-flto`, `-flto=thin`, `-flto=full`, or `-fno-lto` into an [`LtoMode`].
    ///
    /// # Arguments
    ///
    /// * `flag` - Raw CLI flag token.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `flag` specifies an unsupported `-flto=` value.
    pub fn parse_cli_flag(flag: &str) -> Result<Self> {
        match flag {
            "-fno-lto" => Ok(Self::Disabled),
            "-flto=thin" => Ok(Self::Thin),
            "-flto" | "-flto=full" | "-flto=fat" => Ok(Self::Fat),
            other => Err(CoblangError::InvalidCli {
                message: format!(
                    "unsupported LTO flag `{other}` (expected `-flto`, `-flto=thin`, `-flto=full`, or `-fno-lto`)"
                ),
            }),
        }
    }

    /// Returns the human-readable label used in [`CoblangError::LtoPipeline`].
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "NoLTO",
            Self::Thin => "ThinLTO",
            Self::Fat => "FatLTO",
        }
    }
}
