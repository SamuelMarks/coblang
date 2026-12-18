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
                line: crate::span::LineNumber::from_one_based_clamped(line),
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
                line: crate::span::LineNumber::from_one_based_clamped(line),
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
    /// Aggressively optimize for minimum binary size (`-Oz`, ideal for WebAssembly bundles).
    Oz,
}

impl OptimizationLevel {
    /// Returns the CLI flag string (`-O0`, `-O1`, `-O2`, `-O3`, `-Os`, `-Oz`) for this level.
    #[must_use]
    pub const fn as_flag(self) -> &'static str {
        match self {
            Self::O0 => "-O0",
            Self::O1 => "-O1",
            Self::O2 => "-O2",
            Self::O3 => "-O3",
            Self::Os => "-Os",
            Self::Oz => "-Oz",
        }
    }

    /// Parses an [`OptimizationLevel`] from its canonical flag representation.
    ///
    /// # Arguments
    ///
    /// * `flag` - Optimization flag string such as `"-O0"`, `"-Os"`, or `"-Oz"`.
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
            "-Os" => Ok(Self::Os),
            "-Oz" => Ok(Self::Oz),
            _ => Err(CoblangError::ManifestFormat {
                line: crate::span::LineNumber::from_one_based_clamped(line),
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
            line: crate::span::LineNumber::from_one_based_clamped(line),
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
                line: crate::span::LineNumber::from_one_based_clamped(line),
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
                line: crate::span::LineNumber::from_one_based_clamped(line),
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
                line: crate::span::LineNumber::from_one_based_clamped(line),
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
            source_file: String::from("newcob.val"),
            line: crate::span::LineNumber::from_one_based_clamped(line),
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
            Self::V20 => "coblang 0.0.2 [MLIR/LLVM 20]",
            Self::V23 => "coblang 0.0.2 [MLIR/LLVM 23]",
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
    /// LLVM minimum-size preset (`"default<O2>"` paired with `minsize` + `optsize` function attributes across LLVM 20 & 23).
    DefaultOz,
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
            OptimizationLevel::Oz => Self::DefaultOz,
        }
    }

    /// Returns the textual `PassBuilder` pipeline specification passed to `LLVMRunPasses`, or `None` at `-O0`.
    ///
    /// Upstream LLVM 23 removed `"default<Os>"` and `"default<Oz>"` in favor of `"default<O2>"` paired with
    /// `optsize` / `minsize` function attributes, which both LLVM 20 and LLVM 23 honor natively.
    #[must_use]
    pub const fn pipeline_str(self) -> Option<&'static str> {
        match self {
            Self::NoneO0 => None,
            Self::DefaultO1 => Some("default<O1>"),
            Self::DefaultO2 | Self::DefaultOs | Self::DefaultOz => Some("default<O2>"),
            Self::DefaultO3 => Some("default<O3>"),
        }
    }

    /// Returns `true` when defined functions in the module should receive LLVM's `optsize` attribute (`DefaultOs` or `DefaultOz`).
    #[must_use]
    pub const fn requires_optsize_attr(self) -> bool {
        matches!(self, Self::DefaultOs | Self::DefaultOz)
    }

    /// Returns `true` when defined functions in the module should receive LLVM's `minsize` attribute (`DefaultOz`).
    #[must_use]
    pub const fn requires_minsize_attr(self) -> bool {
        matches!(self, Self::DefaultOz)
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

/// Target machine pointer and `usize` / `size_t` storage byte width (`4` bytes on `wasm32`, `8` bytes on 64-bit targets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PointerByteWidth {
    /// 32-bit linear addressing (`4` bytes, `wasm32-*` `ILP32`).
    Bytes4,
    /// 64-bit addressing (`8` bytes, `x86_64`, `aarch64`, and `wasm64-*` `Memory64`).
    Bytes8,
}

impl Default for PointerByteWidth {
    /// Returns the pointer byte width of the active host target (`size_of::<usize>()`).
    fn default() -> Self {
        Self::from_usize_byte_width(size_of::<usize>())
    }
}

impl PointerByteWidth {
    /// Classifies a host or target `usize` byte width (`<= 4` -> [`Self::Bytes4`], otherwise [`Self::Bytes8`]).
    ///
    /// # Arguments
    ///
    /// * `usize_bytes` - Size of `usize` / `void *` in bytes (`4` or `8`).
    #[must_use]
    pub const fn from_usize_byte_width(usize_bytes: usize) -> Self {
        if usize_bytes <= 4 {
            Self::Bytes4
        } else {
            Self::Bytes8
        }
    }

    /// Derives the pointer byte width of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        TargetArch::from_target_triple(triple).pointer_byte_width()
    }

    /// Returns the byte count as a `u8` (`4` or `8`).
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Bytes4 => 4,
            Self::Bytes8 => 8,
        }
    }

    /// Returns the byte count as a `u32` (`4` or `8`).
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Bytes4 => 4,
            Self::Bytes8 => 8,
        }
    }

    /// Returns the byte count as a `usize` (`4` or `8`).
    #[must_use]
    pub const fn as_usize(self) -> usize {
        match self {
            Self::Bytes4 => 4,
            Self::Bytes8 => 8,
        }
    }

    /// Returns the bit width (`32` or `64`).
    #[must_use]
    pub const fn bit_width(self) -> u32 {
        match self {
            Self::Bytes4 => 32,
            Self::Bytes8 => 64,
        }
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
    /// WebAssembly System Interface targets (`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `*-wasi*`).
    Wasi,
    /// Freestanding / browser / JS-hosted WebAssembly targets (`wasm32-unknown-unknown`, `wasm64-unknown-unknown`, `*-emscripten`).
    WasmFreestanding,
    /// Other POSIX/Unix-like targets (`freebsd`, `openbsd`, `netbsd`, etc.).
    OtherUnix,
}

impl TargetOsFamily {
    /// Classifies the operating-system family of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string (e.g. `"x86_64-pc-windows-msvc"` or `"wasm32-wasip1"`).
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        let lower = triple.to_ascii_lowercase();
        if lower.contains("windows") {
            Self::Windows
        } else if lower.contains("apple-darwin") || lower.contains("apple-macosx") {
            Self::MacOs
        } else if lower.contains("linux") {
            Self::Linux
        } else if lower.contains("wasi") {
            Self::Wasi
        } else if lower.starts_with("wasm32") || lower.starts_with("wasm64") {
            Self::WasmFreestanding
        } else {
            Self::OtherUnix
        }
    }

    /// Returns `true` when this OS family targets WebAssembly (`Wasi` or `WasmFreestanding`).
    #[must_use]
    pub const fn is_wasm_family(self) -> bool {
        matches!(self, Self::Wasi | Self::WasmFreestanding)
    }

    /// Returns the default executable file extension (without leading dot) for this OS family.
    #[must_use]
    pub const fn default_exe_extension(self) -> &'static str {
        match self {
            Self::Windows => "exe",
            Self::Wasi | Self::WasmFreestanding => "wasm",
            Self::Linux | Self::MacOs | Self::OtherUnix => "",
        }
    }

    /// Returns the default dynamically loadable COBOL module extension (without leading dot).
    #[must_use]
    pub const fn default_module_extension(self) -> &'static str {
        match self {
            Self::Windows => "dll",
            Self::MacOs => "dylib",
            Self::Wasi | Self::WasmFreestanding => "wasm",
            Self::Linux | Self::OtherUnix => "so",
        }
    }

    /// Returns the default relocatable native object extension (without leading dot).
    #[must_use]
    pub const fn default_object_extension(self) -> &'static str {
        match self {
            Self::Windows => "obj",
            Self::Linux | Self::MacOs | Self::Wasi | Self::WasmFreestanding | Self::OtherUnix => {
                "o"
            }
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
    /// WebAssembly binary module / relocatable object format (`Wasm`, `\0asm`).
    Wasm,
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
            TargetOsFamily::Wasi | TargetOsFamily::WasmFreestanding => Self::Wasm,
            TargetOsFamily::Linux | TargetOsFamily::OtherUnix => Self::Elf,
        }
    }

    /// Returns `true` when this object format is Windows PE/COFF (`Coff`).
    #[must_use]
    pub const fn is_coff(self) -> bool {
        matches!(self, Self::Coff)
    }

    /// Returns `true` when this object format is WebAssembly (`Wasm`).
    #[must_use]
    pub const fn is_wasm(self) -> bool {
        matches!(self, Self::Wasm)
    }
}

/// Byte endianness of a target CPU or virtual architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TargetEndianness {
    /// Least-significant byte at lowest memory address (`x86_64`, `aarch64`, `riscv64`, `powerpc64le`, `i686`, `armv7`, `wasm32`, `wasm64`).
    #[default]
    Little,
    /// Most-significant byte at lowest memory address (`s390x` IBM Z, `powerpc64` Linux/AIX).
    Big,
}

impl TargetEndianness {
    /// Derives the byte endianness of a target triple string.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        TargetArch::from_target_triple(triple).endianness()
    }

    /// Returns `true` when this target stores multi-byte native integers most-significant-byte first (`Big`).
    #[must_use]
    pub const fn is_big_endian(self) -> bool {
        matches!(self, Self::Big)
    }
}

/// CPU or virtual-ISA instruction-set architecture of a target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetArch {
    /// 64-bit x86 (`x86_64` / `amd64`).
    X86_64,
    /// 64-bit ARM (`aarch64` / `arm64`).
    Aarch64,
    /// 64-bit IBM Z / z/Architecture big-endian (`s390x`).
    S390x,
    /// 64-bit little-endian Power ISA (`powerpc64le` / `ppc64le`).
    PowerPc64Le,
    /// 64-bit big-endian Power ISA (`powerpc64` / `ppc64`, including Linux & IBM AIX).
    PowerPc64,
    /// 64-bit RISC-V (`riscv64` / `riscv64gc`).
    Riscv64,
    /// 32-bit x86 (`i686` / `i586` / `i386`).
    X86,
    /// 32-bit ARM (`armv7` / `arm` / `thumbv7`).
    Arm32,
    /// 32-bit WebAssembly (`wasm32`).
    Wasm32,
    /// 64-bit `Memory64` WebAssembly (`wasm64`).
    Wasm64,
    /// Any other target architecture.
    Other,
}

impl TargetArch {
    /// Classifies the architecture prefix of `triple`.
    ///
    /// # Arguments
    ///
    /// * `triple` - LLVM/Rust target triple string.
    #[must_use]
    pub fn from_target_triple(triple: &str) -> Self {
        let lower = triple.to_ascii_lowercase();
        let arch_tok = lower.split('-').next().unwrap_or(lower.as_str());
        if arch_tok == "x86_64" || arch_tok == "amd64" {
            Self::X86_64
        } else if arch_tok.starts_with("aarch64") || arch_tok.starts_with("arm64") {
            Self::Aarch64
        } else if arch_tok == "s390x" || arch_tok == "systemz" {
            Self::S390x
        } else if arch_tok == "powerpc64le" || arch_tok == "ppc64le" {
            Self::PowerPc64Le
        } else if arch_tok == "powerpc64" || arch_tok == "ppc64" {
            Self::PowerPc64
        } else if arch_tok.starts_with("riscv64") {
            Self::Riscv64
        } else if matches!(arch_tok, "i686" | "i586" | "i486" | "i386" | "x86") {
            Self::X86
        } else if arch_tok.starts_with("arm") || arch_tok.starts_with("thumbv7") {
            Self::Arm32
        } else if arch_tok.starts_with("wasm32") {
            Self::Wasm32
        } else if arch_tok.starts_with("wasm64") {
            Self::Wasm64
        } else {
            Self::Other
        }
    }

    /// Returns `true` when this architecture is 32-bit or 64-bit WebAssembly (`Wasm32` or `Wasm64`).
    #[must_use]
    pub const fn is_wasm(self) -> bool {
        matches!(self, Self::Wasm32 | Self::Wasm64)
    }

    /// Returns the native byte order ([`TargetEndianness`]) of this target architecture.
    #[must_use]
    pub const fn endianness(self) -> TargetEndianness {
        match self {
            Self::S390x | Self::PowerPc64 => TargetEndianness::Big,
            Self::X86_64
            | Self::Aarch64
            | Self::PowerPc64Le
            | Self::Riscv64
            | Self::X86
            | Self::Arm32
            | Self::Wasm32
            | Self::Wasm64
            | Self::Other => TargetEndianness::Little,
        }
    }

    /// Returns the native pointer and `usize` storage byte width for this architecture.
    #[must_use]
    pub const fn pointer_byte_width(self) -> PointerByteWidth {
        match self {
            Self::X86 | Self::Arm32 | Self::Wasm32 => PointerByteWidth::Bytes4,
            Self::X86_64
            | Self::Aarch64
            | Self::S390x
            | Self::PowerPc64Le
            | Self::PowerPc64
            | Self::Riscv64
            | Self::Wasm64
            | Self::Other => PointerByteWidth::Bytes8,
        }
    }

    /// Returns the MSVC `link.exe` / `lld-link.exe` `/MACHINE:` flag for this architecture.
    #[must_use]
    pub const fn msvc_machine_flag(self) -> &'static str {
        match self {
            Self::Aarch64 => "/MACHINE:ARM64",
            Self::X86 => "/MACHINE:X86",
            Self::Arm32 => "/MACHINE:ARM",
            Self::X86_64
            | Self::S390x
            | Self::PowerPc64Le
            | Self::PowerPc64
            | Self::Riscv64
            | Self::Wasm32
            | Self::Wasm64
            | Self::Other => "/MACHINE:X64",
        }
    }
}

/// C integer/pointer data model (`ILP32`, `LP64`, or Windows `LLP64`) governing `SIGNED-LONG` and pointer widths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetDataModel {
    /// 32-bit `int`, 32-bit `long`, and 32-bit pointers/`size_t` (`4` bytes each, standard on `wasm32-*`, `i686-*`, and `armv7-*`).
    Ilp32,
    /// 64-bit `long` and 64-bit pointers (`8` bytes for `SIGNED-LONG` and pointers, standard on 64-bit Unix and `wasm64-*`).
    Lp64,
    /// 32-bit `long` and 64-bit `long long`/pointers (`4` bytes for `SIGNED-LONG`, `8` bytes for pointers, standard on 64-bit Windows MSVC).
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
        if TargetArch::from_target_triple(triple).pointer_byte_width() == PointerByteWidth::Bytes4 {
            return Self::Ilp32;
        }
        match TargetOsFamily::from_target_triple(triple) {
            TargetOsFamily::Windows => Self::Llp64,
            TargetOsFamily::Linux
            | TargetOsFamily::MacOs
            | TargetOsFamily::Wasi
            | TargetOsFamily::WasmFreestanding
            | TargetOsFamily::OtherUnix => Self::Lp64,
        }
    }

    /// Returns the compile-time byte width of C `long` (`SIGNED-LONG` / `UNSIGNED-LONG` in COBOL).
    #[must_use]
    pub const fn c_long_byte_width(self) -> u8 {
        match self {
            Self::Lp64 => 8,
            Self::Ilp32 | Self::Llp64 => 4,
        }
    }

    /// Returns the compile-time pointer / `USAGE INDEX` / `usize` byte width (`4` on `Ilp32`, `8` on `Lp64`/`Llp64`).
    #[must_use]
    pub const fn pointer_byte_width(self) -> PointerByteWidth {
        match self {
            Self::Ilp32 => PointerByteWidth::Bytes4,
            Self::Lp64 | Self::Llp64 => PointerByteWidth::Bytes8,
        }
    }

    /// Returns the bit width of `usize` / `size_t` (`32` on `Ilp32`, `64` on `Lp64`/`Llp64`).
    #[must_use]
    pub const fn usize_bit_width(self) -> u32 {
        self.pointer_byte_width().bit_width()
    }
}

/// System linker command-line flavor used to produce executables, shared modules, and `.wasm` binaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkerFlavor {
    /// POSIX/Unix C compiler driver (`cc`, `clang`, `gcc`).
    UnixCc,
    /// Microsoft Visual C++ linker (`link.exe`).
    MsvcLink,
    /// LLVM COFF linker (`lld-link.exe` / `lld-link`).
    LldLink,
    /// LLVM WebAssembly linker (`wasm-ld` / `wasm-ld.exe` / `rust-lld -flavor wasm`).
    WasmLd,
}

impl LinkerFlavor {
    /// Returns `true` when this linker uses MSVC `/FLAG` command-line syntax (`MsvcLink` or `LldLink`).
    #[must_use]
    pub const fn is_msvc_style(self) -> bool {
        matches!(self, Self::MsvcLink | Self::LldLink)
    }

    /// Returns `true` when this linker is LLVM's WebAssembly linker (`WasmLd`).
    #[must_use]
    pub const fn is_wasm_ld(self) -> bool {
        matches!(self, Self::WasmLd)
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

impl core::fmt::Display for MsvcCrtLinkage {
    /// Formats this CRT linkage mode as its MSVC flag (`"/MD"` or `"/MT"`).
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.cl_flag())
    }
}

/// Debug metadata format emitted into compiled LLVM modules and object files when `-g` is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugInfoFormat {
    /// Debug metadata emission disabled.
    None,
    /// Standard DWARF v4 debug info (`.debug_info`, default on ELF, Mach-O, and WASM).
    DwarfV4,
    /// Standard DWARF v5 debug info (`-gdwarf-5`).
    DwarfV5,
    /// Microsoft `CodeView` debug info (`.debug$S` / `.debug$T` + `.pdb`, default on Windows PE/COFF).
    CodeViewPdb,
}

impl DebugInfoFormat {
    /// Returns the default active [`DebugInfoFormat`] when `-g` is passed for `object_format`.
    ///
    /// # Arguments
    ///
    /// * `object_format` - Target container format (`Elf`, `MachO`, `Coff`, or `Wasm`).
    #[must_use]
    pub const fn default_for_object_format(object_format: TargetObjectFormat) -> Self {
        match object_format {
            TargetObjectFormat::Coff => Self::CodeViewPdb,
            TargetObjectFormat::Elf | TargetObjectFormat::MachO | TargetObjectFormat::Wasm => {
                Self::DwarfV4
            }
        }
    }

    /// Returns the human-readable format label used in [`CoblangError::DebugInfoEmission`].
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::DwarfV4 => "DWARF-v4",
            Self::DwarfV5 => "DWARF-v5",
            Self::CodeViewPdb => "CodeView-PDB",
        }
    }
}

impl core::fmt::Display for DebugInfoFormat {
    /// Formats this debug info format using [`Self::label`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.label())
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

impl core::fmt::Display for LtoMode {
    /// Formats this LTO mode using [`Self::label`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.label())
    }
}

/// First-class WebAssembly target triple classification supported by `coblang`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmTargetTripleKind {
    /// WASI Preview 1 (`wasm32-wasip1` / legacy alias `wasm32-wasi`).
    Wasm32Wasip1,
    /// WASI Preview 1 with shared linear memory and atomic threads (`wasm32-wasip1-threads`).
    Wasm32Wasip1Threads,
    /// WASI Preview 2 Component Model (`wasm32-wasip2`).
    Wasm32Wasip2,
    /// Freestanding 32-bit WebAssembly for browsers, Node.js, and edge runtimes (`wasm32-unknown-unknown`).
    Wasm32UnknownUnknown,
    /// Freestanding 64-bit `Memory64` WebAssembly (`wasm64-unknown-unknown`).
    Wasm64UnknownUnknown,
}

impl WasmTargetTripleKind {
    /// Ordered slice of all supported [`WasmTargetTripleKind`] variants.
    pub const ALL: &'static [Self] = &[
        Self::Wasm32Wasip1,
        Self::Wasm32Wasip1Threads,
        Self::Wasm32Wasip2,
        Self::Wasm32UnknownUnknown,
        Self::Wasm64UnknownUnknown,
    ];

    /// Parses a WebAssembly target triple string into a [`WasmTargetTripleKind`].
    ///
    /// # Arguments
    ///
    /// * `triple` - Candidate Rust or LLVM target triple string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `triple` is not a recognized WebAssembly target triple.
    pub fn parse_triple(triple: &str) -> Result<Self> {
        let lower = triple.trim().to_ascii_lowercase();
        match lower.as_str() {
            "wasm32-wasip1" | "wasm32-wasi" | "wasm32-unknown-wasi" => Ok(Self::Wasm32Wasip1),
            "wasm32-wasip1-threads" | "wasm32-wasi-threads" => Ok(Self::Wasm32Wasip1Threads),
            "wasm32-wasip2" => Ok(Self::Wasm32Wasip2),
            "wasm32-unknown-unknown" => Ok(Self::Wasm32UnknownUnknown),
            "wasm64-unknown-unknown" => Ok(Self::Wasm64UnknownUnknown),
            _ => Err(CoblangError::InvalidCli {
                message: format!(
                    "unsupported WebAssembly target triple `{triple}` (expected `wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, `wasm32-unknown-unknown`, or `wasm64-unknown-unknown`)"
                ),
            }),
        }
    }

    /// Returns the canonical Rust target triple string for this WebAssembly target.
    #[must_use]
    pub const fn canonical_triple_str(self) -> &'static str {
        match self {
            Self::Wasm32Wasip1 => "wasm32-wasip1",
            Self::Wasm32Wasip1Threads => "wasm32-wasip1-threads",
            Self::Wasm32Wasip2 => "wasm32-wasip2",
            Self::Wasm32UnknownUnknown => "wasm32-unknown-unknown",
            Self::Wasm64UnknownUnknown => "wasm64-unknown-unknown",
        }
    }

    /// Returns the LLVM 20/23 `TargetMachine` triple string corresponding to `self`
    /// (`wasm32-wasi` is accepted universally across both LLVM 20 and LLVM 23 for WASI Preview 1/2).
    #[must_use]
    pub const fn llvm_target_triple_str(self) -> &'static str {
        match self {
            Self::Wasm32Wasip1 | Self::Wasm32Wasip1Threads | Self::Wasm32Wasip2 => "wasm32-wasi",
            Self::Wasm32UnknownUnknown => "wasm32-unknown-unknown",
            Self::Wasm64UnknownUnknown => "wasm64-unknown-unknown",
        }
    }

    /// Returns `true` when this target uses 64-bit `Memory64` linear addressing (`Wasm64UnknownUnknown`).
    #[must_use]
    pub const fn is_memory64(self) -> bool {
        matches!(self, Self::Wasm64UnknownUnknown)
    }

    /// Returns `true` when this target uses shared linear memory and WebAssembly atomic threads.
    #[must_use]
    pub const fn is_threaded(self) -> bool {
        matches!(self, Self::Wasm32Wasip1Threads)
    }
}

/// WebAssembly guest module entry and lifecycle execution model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmExecutionModel {
    /// WASI Preview 1 command binary (`_start` via `crt1-command.o` + `@main`, default for `-x` on `wasip1`).
    WasiCommand,
    /// WASI Preview 1 reactor module (`_initialize` / `--no-entry`, default for `-m` on `wasip1`).
    WasiReactor,
    /// WASI Preview 2 Component Model binary (`.wasm` component + WIT interface, default on `wasip2`).
    WasiP2Component,
    /// Freestanding zero-OS library module (`--no-entry`, default on `wasm32-unknown-unknown` and `wasm64-unknown-unknown`).
    FreestandingReactor,
}

impl WasmExecutionModel {
    /// Selects the default [`WasmExecutionModel`] for `(kind, is_shared_module)`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`WasmTargetTripleKind`].
    /// * `is_shared_module` - `true` when `-m` / `-shared` (`CompileModule`) was requested, `false` for `-x`.
    #[must_use]
    pub const fn default_for_target(kind: WasmTargetTripleKind, is_shared_module: bool) -> Self {
        match kind {
            WasmTargetTripleKind::Wasm32Wasip1 | WasmTargetTripleKind::Wasm32Wasip1Threads => {
                if is_shared_module {
                    Self::WasiReactor
                } else {
                    Self::WasiCommand
                }
            }
            WasmTargetTripleKind::Wasm32Wasip2 => {
                if is_shared_module {
                    Self::WasiReactor
                } else {
                    Self::WasiP2Component
                }
            }
            WasmTargetTripleKind::Wasm32UnknownUnknown
            | WasmTargetTripleKind::Wasm64UnknownUnknown => Self::FreestandingReactor,
        }
    }

    /// Returns `true` when `wasm-ld` should link a `_start` C `@main` entrypoint (`WasiCommand` or command-wrapped `WasiP2Component`).
    #[must_use]
    pub const fn requires_command_main(self) -> bool {
        matches!(self, Self::WasiCommand | Self::WasiP2Component)
    }
}

/// Standardized WebAssembly ISA subtarget extension toggled in LLVM `TargetMachine` and Binaryen `wasm-opt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WasmSubtargetFeature {
    /// Bulk memory operations (`memory.copy`, `memory.fill`, `memory.init`, `data.drop`).
    BulkMemory,
    /// Sign-extension operators (`i32.extend8_s`, `i64.extend32_s`, etc.).
    SignExt,
    /// Imported and exported mutable globals.
    MutableGlobals,
    /// Non-trapping saturating float-to-integer conversions (`i32.trunc_sat_f64_s`, etc.).
    NontrappingFpToInt,
    /// Multi-value function and block results.
    MultiValue,
    /// Extended constant expressions in global/data initializers.
    ExtendedConst,
    /// `funcref` / `externref` reference types and multiple tables.
    ReferenceTypes,
    /// Fixed-width 128-bit SIMD vector instructions (`v128`).
    Simd128,
    /// Relaxed 128-bit SIMD instructions (`relaxed-simd`).
    RelaxedSimd,
    /// Tail-call instructions (`return_call`, `return_call_indirect`).
    TailCall,
    /// Shared-memory atomic instructions (`atomics`).
    Atomics,
    /// Native WebAssembly structured exception handling (`exception-handling`).
    ExceptionHandling,
    /// 64-bit linear memory addressing (`memory64`).
    Memory64,
}

impl WasmSubtargetFeature {
    /// Complete ordered slice of all [`WasmSubtargetFeature`] variants.
    pub const ALL: &'static [Self] = &[
        Self::BulkMemory,
        Self::SignExt,
        Self::MutableGlobals,
        Self::NontrappingFpToInt,
        Self::MultiValue,
        Self::ExtendedConst,
        Self::ReferenceTypes,
        Self::Simd128,
        Self::RelaxedSimd,
        Self::TailCall,
        Self::Atomics,
        Self::ExceptionHandling,
        Self::Memory64,
    ];

    /// Returns the LLVM `+feature` token (e.g. `"+simd128"`) passed to `LLVMCreateTargetMachine`.
    #[must_use]
    pub const fn llvm_enable_token(self) -> &'static str {
        match self {
            Self::BulkMemory => "+bulk-memory",
            Self::SignExt => "+sign-ext",
            Self::MutableGlobals => "+mutable-globals",
            Self::NontrappingFpToInt => "+nontrapping-fptoint",
            Self::MultiValue => "+multivalue",
            Self::ExtendedConst => "+extended-const",
            Self::ReferenceTypes => "+reference-types",
            Self::Simd128 => "+simd128",
            Self::RelaxedSimd => "+relaxed-simd",
            Self::TailCall => "+tail-call",
            Self::Atomics => "+atomics",
            Self::ExceptionHandling => "+exception-handling",
            Self::Memory64 => "+memory64",
        }
    }

    /// Returns the Binaryen `wasm-opt` `--enable-*` flag corresponding to `self`.
    #[must_use]
    pub const fn wasm_opt_enable_flag(self) -> &'static str {
        match self {
            Self::BulkMemory => "--enable-bulk-memory",
            Self::SignExt => "--enable-sign-ext",
            Self::MutableGlobals => "--enable-mutable-globals",
            Self::NontrappingFpToInt => "--enable-nontrapping-float-to-int",
            Self::MultiValue => "--enable-multivalue",
            Self::ExtendedConst => "--enable-extended-const",
            Self::ReferenceTypes => "--enable-reference-types",
            Self::Simd128 => "--enable-simd",
            Self::RelaxedSimd => "--enable-relaxed-simd",
            Self::TailCall => "--enable-tail-call",
            Self::Atomics => "--enable-threads",
            Self::ExceptionHandling => "--enable-exception-handling",
            Self::Memory64 => "--enable-memory64",
        }
    }
}

/// Curated WebAssembly ISA feature preset selectable via `-mwasm-profile=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmFeatureProfile {
    /// Original 2017 WebAssembly 1.0 MVP with zero post-MVP extensions.
    Mvp,
    /// Universal modern WebAssembly baseline (`bulk-memory`, `sign-ext`, `mutable-globals`, `nontrapping-fptoint`, `multivalue`, `extended-const`, `reference-types`).
    ModernBaseline,
    /// High-throughput COBOL execution preset (`ModernBaseline` + `simd128` + `tail-call`, default at `-O2`/`-O3`).
    HighPerfSimdTailCall,
    /// Shared-memory threaded WASI preset (`HighPerfSimdTailCall` + `atomics`).
    ThreadsSharedMem,
    /// 64-bit `Memory64` preset (`HighPerfSimdTailCall` + `memory64`).
    Memory64Simd,
}

impl WasmFeatureProfile {
    /// Parses a `-mwasm-profile=<name>` CLI token into a [`WasmFeatureProfile`].
    ///
    /// # Arguments
    ///
    /// * `token` - Profile name (`"mvp"`, `"modern"`, `"max-perf"`, `"threads"`, or `"memory64"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `token` is unrecognized.
    pub fn parse_cli_value(token: &str) -> Result<Self> {
        match token.trim() {
            "mvp" => Ok(Self::Mvp),
            "modern" | "baseline" => Ok(Self::ModernBaseline),
            "max-perf" | "simd" => Ok(Self::HighPerfSimdTailCall),
            "threads" => Ok(Self::ThreadsSharedMem),
            "memory64" | "wasm64" => Ok(Self::Memory64Simd),
            other => Err(CoblangError::InvalidCli {
                message: format!(
                    "unsupported `-mwasm-profile` value `{other}` (expected `mvp`, `modern`, `max-perf`, `threads`, or `memory64`)"
                ),
            }),
        }
    }

    /// Selects the default [`WasmFeatureProfile`] for `(kind, opt_level)`.
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`WasmTargetTripleKind`].
    /// * `opt_level` - Requested [`OptimizationLevel`].
    #[must_use]
    pub const fn default_for_target(
        kind: WasmTargetTripleKind,
        opt_level: OptimizationLevel,
    ) -> Self {
        if kind.is_memory64() {
            Self::Memory64Simd
        } else if kind.is_threaded() {
            Self::ThreadsSharedMem
        } else if matches!(opt_level, OptimizationLevel::O2 | OptimizationLevel::O3) {
            Self::HighPerfSimdTailCall
        } else {
            Self::ModernBaseline
        }
    }
}

/// Deterministic bitmask set of enabled [`WasmSubtargetFeature`] extensions for a compilation job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct WasmFeatureSet {
    /// Bit `i` indicates whether `WasmSubtargetFeature` ordinal `i` is enabled.
    bits: u32,
}

impl WasmFeatureSet {
    /// Constructs an empty [`WasmFeatureSet`] (`Mvp`).
    #[must_use]
    pub const fn empty() -> Self {
        Self { bits: 0 }
    }

    /// Constructs the [`WasmFeatureSet`] corresponding to `profile`.
    ///
    /// # Arguments
    ///
    /// * `profile` - Preset [`WasmFeatureProfile`].
    #[must_use]
    pub fn from_profile(profile: WasmFeatureProfile) -> Self {
        let mut set = Self::empty();
        if profile == WasmFeatureProfile::Mvp {
            return set;
        }
        for feat in [
            WasmSubtargetFeature::BulkMemory,
            WasmSubtargetFeature::SignExt,
            WasmSubtargetFeature::MutableGlobals,
            WasmSubtargetFeature::NontrappingFpToInt,
            WasmSubtargetFeature::MultiValue,
            WasmSubtargetFeature::ExtendedConst,
            WasmSubtargetFeature::ReferenceTypes,
        ] {
            set.enable(feat);
        }
        if matches!(
            profile,
            WasmFeatureProfile::HighPerfSimdTailCall
                | WasmFeatureProfile::ThreadsSharedMem
                | WasmFeatureProfile::Memory64Simd
        ) {
            set.enable(WasmSubtargetFeature::Simd128);
            set.enable(WasmSubtargetFeature::TailCall);
        }
        if profile == WasmFeatureProfile::ThreadsSharedMem {
            set.enable(WasmSubtargetFeature::Atomics);
        }
        if profile == WasmFeatureProfile::Memory64Simd {
            set.enable(WasmSubtargetFeature::Memory64);
        }
        set
    }

    /// Returns the bitmask `1 << ordinal` for `feature`.
    ///
    /// # Arguments
    ///
    /// * `feature` - Target [`WasmSubtargetFeature`].
    #[must_use]
    const fn mask_of(feature: WasmSubtargetFeature) -> u32 {
        1_u32 << (feature as u32)
    }

    /// Enables `feature` in this set.
    ///
    /// # Arguments
    ///
    /// * `feature` - [`WasmSubtargetFeature`] to enable.
    pub const fn enable(&mut self, feature: WasmSubtargetFeature) {
        self.bits |= Self::mask_of(feature);
    }

    /// Disables `feature` in this set.
    ///
    /// # Arguments
    ///
    /// * `feature` - [`WasmSubtargetFeature`] to disable.
    pub const fn disable(&mut self, feature: WasmSubtargetFeature) {
        self.bits &= !Self::mask_of(feature);
    }

    /// Returns `true` if `feature` is enabled in this set.
    ///
    /// # Arguments
    ///
    /// * `feature` - [`WasmSubtargetFeature`] to query.
    #[must_use]
    pub const fn contains(self, feature: WasmSubtargetFeature) -> bool {
        (self.bits & Self::mask_of(feature)) != 0
    }

    /// Applies a `-m<feat>` or `-mno-<feat>` WebAssembly CLI flag if recognized, returning `true` when matched.
    ///
    /// # Arguments
    ///
    /// * `flag` - Candidate CLI flag string (e.g. `"-msimd128"`, `"-mno-tail-call"`).
    pub fn apply_cli_toggle(&mut self, flag: &str) -> bool {
        match flag {
            "-mbulk-memory" => self.enable(WasmSubtargetFeature::BulkMemory),
            "-mno-bulk-memory" => self.disable(WasmSubtargetFeature::BulkMemory),
            "-msign-ext" => self.enable(WasmSubtargetFeature::SignExt),
            "-mno-sign-ext" => self.disable(WasmSubtargetFeature::SignExt),
            "-mmutable-globals" => self.enable(WasmSubtargetFeature::MutableGlobals),
            "-mno-mutable-globals" => self.disable(WasmSubtargetFeature::MutableGlobals),
            "-mnontrapping-fptoint" => self.enable(WasmSubtargetFeature::NontrappingFpToInt),
            "-mno-nontrapping-fptoint" => self.disable(WasmSubtargetFeature::NontrappingFpToInt),
            "-mmultivalue" => self.enable(WasmSubtargetFeature::MultiValue),
            "-mno-multivalue" => self.disable(WasmSubtargetFeature::MultiValue),
            "-mextended-const" => self.enable(WasmSubtargetFeature::ExtendedConst),
            "-mno-extended-const" => self.disable(WasmSubtargetFeature::ExtendedConst),
            "-mreference-types" => self.enable(WasmSubtargetFeature::ReferenceTypes),
            "-mno-reference-types" => self.disable(WasmSubtargetFeature::ReferenceTypes),
            "-msimd128" => self.enable(WasmSubtargetFeature::Simd128),
            "-mno-simd128" => self.disable(WasmSubtargetFeature::Simd128),
            "-mrelaxed-simd" => {
                self.enable(WasmSubtargetFeature::Simd128);
                self.enable(WasmSubtargetFeature::RelaxedSimd);
            }
            "-mno-relaxed-simd" => self.disable(WasmSubtargetFeature::RelaxedSimd),
            "-mtail-call" => self.enable(WasmSubtargetFeature::TailCall),
            "-mno-tail-call" => self.disable(WasmSubtargetFeature::TailCall),
            "-matomics" | "-pthread" => self.enable(WasmSubtargetFeature::Atomics),
            "-mno-atomics" => self.disable(WasmSubtargetFeature::Atomics),
            "-mexception-handling" => self.enable(WasmSubtargetFeature::ExceptionHandling),
            "-mno-exception-handling" => self.disable(WasmSubtargetFeature::ExceptionHandling),
            "-mmemory64" => self.enable(WasmSubtargetFeature::Memory64),
            "-mno-memory64" => self.disable(WasmSubtargetFeature::Memory64),
            _ => return false,
        }
        true
    }

    /// Formats the comma-separated LLVM target feature string (e.g. `"+bulk-memory,+simd128"`).
    #[must_use]
    pub fn to_llvm_feature_csv(self) -> String {
        let mut out = Vec::new();
        for &feat in WasmSubtargetFeature::ALL {
            if self.contains(feat) {
                out.push(feat.llvm_enable_token());
            }
        }
        out.join(",")
    }

    /// Returns the ordered Binaryen `wasm-opt` `--enable-*` flag vector for all enabled features.
    #[must_use]
    pub fn to_wasm_opt_flags(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for &feat in WasmSubtargetFeature::ALL {
            if self.contains(feat) {
                out.push(feat.wasm_opt_enable_flag());
            }
        }
        out
    }
}

/// Post-link Binaryen `wasm-opt` execution policy (`-fwasm-opt` vs `-fno-wasm-opt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmOptMode {
    /// Run `wasm-opt` automatically at `-O1`..`-Oz` whenever the `wasm-opt` binary is available.
    Auto,
    /// Require `wasm-opt` to run (`-fwasm-opt`), failing compilation if `wasm-opt` cannot be found.
    Required,
    /// Skip post-link `wasm-opt` passes (`-fno-wasm-opt` or `-O0`).
    Disabled,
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

/// Batch I/O optimization hint specified on `FILE-CONTROL` `LOCK MODE` (`WITH MASS-UPDATE` / `WITH BULK-ADDITION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileLockBatchHint {
    /// Standard per-operation lock and write-through semantics.
    #[default]
    None,
    /// `WITH MASS-UPDATE`: exclusive file write gate with retained clean-page cache coherence.
    MassUpdate,
    /// `WITH BULK-ADDITION`: deferred leaf-split flush for high-throughput indexed bulk loading.
    BulkAddition,
}

/// Strongly-typed character encoding / CCSID identifier supported by the clean-room transcoding engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CodepageId {
    /// 7-bit US-ASCII (`CCSID 367`).
    Ascii,
    /// Unicode UTF-8 (`CCSID 1208`).
    Utf8,
    /// Unicode UTF-16 little-endian (`CCSID 1202`).
    Utf16Le,
    /// Unicode UTF-16 big-endian (`CCSID 1200`).
    Utf16Be,
    /// Unicode UTF-32 little-endian (`CCSID 1234`).
    Utf32Le,
    /// Unicode UTF-32 big-endian (`CCSID 1232`).
    Utf32Be,
    /// ISO/IEC 8859-1 Western European Latin-1 (`CCSID 819`).
    Iso8859_1,
    /// ISO/IEC 8859-2 Central/Eastern European Latin-2 (`CCSID 912`).
    Iso8859_2,
    /// ISO/IEC 8859-15 Western European Latin-9 with Euro sign (`CCSID 923`).
    Iso8859_15,
    /// Microsoft Windows-1252 Western European (`CCSID 1252`).
    Windows1252,
    /// IBM PC OEM US (`CP437`, `CCSID 437`).
    Cp437,
    /// IBM PC OEM Multilingual Latin-1 (`CP850`, `CCSID 850`).
    Cp850,
    /// IBM PC OEM Multilingual Latin-1 + Euro (`CP858`, `CCSID 858`).
    Cp858,
    /// IBM EBCDIC US/Canada (`CP037`, `CCSID 37`).
    Ibm037,
    /// IBM EBCDIC Germany/Austria (`CP273`, `CCSID 273`).
    Ibm273,
    /// IBM EBCDIC Denmark/Norway (`CP277`, `CCSID 277`).
    Ibm277,
    /// IBM EBCDIC Finland/Sweden (`CP278`, `CCSID 278`).
    Ibm278,
    /// IBM EBCDIC Italy (`CP280`, `CCSID 280`).
    Ibm280,
    /// IBM EBCDIC Spain/Latin America (`CP284`, `CCSID 284`).
    Ibm284,
    /// IBM EBCDIC United Kingdom (`CP285`, `CCSID 285`).
    Ibm285,
    /// IBM EBCDIC France (`CP297`, `CCSID 297`).
    Ibm297,
    /// IBM EBCDIC International (`CP500`, `CCSID 500`).
    Ibm500,
    /// IBM EBCDIC Open Systems / z/OS USS Latin-1 (`CP1047`, `CCSID 1047`).
    Ibm1047,
    /// IBM EBCDIC US/Canada with Euro (`CP1140`, `CCSID 1140`).
    Ibm1140,
    /// Japanese `Shift_JIS` / Microsoft CP932 (`CCSID 932`).
    ShiftJisCp932,
    /// Japanese Extended Unix Code (`EUC-JP`, `CCSID 954`).
    EucJp,
    /// Chinese National Standard `GB18030` (`CCSID 54936` / `1392`).
    Gb18030,
    /// Traditional Chinese `Big5` (`CCSID 950`).
    Big5,
}

impl CodepageId {
    /// Complete ordered slice of all built-in [`CodepageId`] variants (`28` codepages).
    pub const ALL: &'static [Self] = &[
        Self::Ascii,
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Utf32Le,
        Self::Utf32Be,
        Self::Iso8859_1,
        Self::Iso8859_2,
        Self::Iso8859_15,
        Self::Windows1252,
        Self::Cp437,
        Self::Cp850,
        Self::Cp858,
        Self::Ibm037,
        Self::Ibm273,
        Self::Ibm277,
        Self::Ibm278,
        Self::Ibm280,
        Self::Ibm284,
        Self::Ibm285,
        Self::Ibm297,
        Self::Ibm500,
        Self::Ibm1047,
        Self::Ibm1140,
        Self::ShiftJisCp932,
        Self::EucJp,
        Self::Gb18030,
        Self::Big5,
    ];

    /// Returns the canonical IANA / IBM display name for this codepage.
    #[must_use]
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Ascii => "US-ASCII",
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Utf32Le => "UTF-32LE",
            Self::Utf32Be => "UTF-32BE",
            Self::Iso8859_1 => "ISO-8859-1",
            Self::Iso8859_2 => "ISO-8859-2",
            Self::Iso8859_15 => "ISO-8859-15",
            Self::Windows1252 => "WINDOWS-1252",
            Self::Cp437 => "CP437",
            Self::Cp850 => "CP850",
            Self::Cp858 => "CP858",
            Self::Ibm037 => "IBM037",
            Self::Ibm273 => "IBM273",
            Self::Ibm277 => "IBM277",
            Self::Ibm278 => "IBM278",
            Self::Ibm280 => "IBM280",
            Self::Ibm284 => "IBM284",
            Self::Ibm285 => "IBM285",
            Self::Ibm297 => "IBM297",
            Self::Ibm500 => "IBM500",
            Self::Ibm1047 => "IBM1047",
            Self::Ibm1140 => "IBM1140",
            Self::ShiftJisCp932 => "SHIFT_JIS",
            Self::EucJp => "EUC-JP",
            Self::Gb18030 => "GB18030",
            Self::Big5 => "BIG5",
        }
    }

    /// Returns the primary IBM Coded Character Set Identifier (`CCSID`) number for this codepage.
    #[must_use]
    pub const fn ccsid(self) -> u32 {
        match self {
            Self::Ascii => 367,
            Self::Utf8 => 1208,
            Self::Utf16Le => 1202,
            Self::Utf16Be => 1200,
            Self::Utf32Le => 1234,
            Self::Utf32Be => 1232,
            Self::Iso8859_1 => 819,
            Self::Iso8859_2 => 912,
            Self::Iso8859_15 => 923,
            Self::Windows1252 => 1252,
            Self::Cp437 => 437,
            Self::Cp850 => 850,
            Self::Cp858 => 858,
            Self::Ibm037 => 37,
            Self::Ibm273 => 273,
            Self::Ibm277 => 277,
            Self::Ibm278 => 278,
            Self::Ibm280 => 280,
            Self::Ibm284 => 284,
            Self::Ibm285 => 285,
            Self::Ibm297 => 297,
            Self::Ibm500 => 500,
            Self::Ibm1047 => 1047,
            Self::Ibm1140 => 1140,
            Self::ShiftJisCp932 => 932,
            Self::EucJp => 954,
            Self::Gb18030 => 54936,
            Self::Big5 => 950,
        }
    }

    /// Resolves a [`CodepageId`] from an IBM numeric `CCSID` code (e.g. `1208`, `1140`, `37`, `932`, `1392`).
    ///
    /// # Arguments
    ///
    /// * `ccsid` - Numeric IBM/ISO CCSID identifier.
    #[must_use]
    pub const fn from_ccsid(ccsid: u32) -> Option<Self> {
        match ccsid {
            367 | 20127 => Some(Self::Ascii),
            1208 | 65001 => Some(Self::Utf8),
            1202 | 1201 => Some(Self::Utf16Le),
            1200 => Some(Self::Utf16Be),
            1234 => Some(Self::Utf32Le),
            1232 => Some(Self::Utf32Be),
            819 | 28591 => Some(Self::Iso8859_1),
            912 | 28592 => Some(Self::Iso8859_2),
            923 | 28605 => Some(Self::Iso8859_15),
            1252 | 5348 => Some(Self::Windows1252),
            437 => Some(Self::Cp437),
            850 => Some(Self::Cp850),
            858 => Some(Self::Cp858),
            37 => Some(Self::Ibm037),
            273 => Some(Self::Ibm273),
            277 => Some(Self::Ibm277),
            278 => Some(Self::Ibm278),
            280 => Some(Self::Ibm280),
            284 => Some(Self::Ibm284),
            285 => Some(Self::Ibm285),
            297 => Some(Self::Ibm297),
            500 => Some(Self::Ibm500),
            1047 => Some(Self::Ibm1047),
            1140 => Some(Self::Ibm1140),
            932 | 943 => Some(Self::ShiftJisCp932),
            954 | 51932 => Some(Self::EucJp),
            1392 | 54936 | 936 => Some(Self::Gb18030),
            950 => Some(Self::Big5),
            _ => None,
        }
    }

    /// Resolves a [`CodepageId`] from a case-insensitive `iconv`, CLI `-fexec-charset`, or numeric CCSID string.
    ///
    /// # Arguments
    ///
    /// * `raw` - Encoding alias (e.g. `"IBM1140"`, `"CP1140"`, `"Shift_JIS"`, `"UTF-8"`, `"1208"`).
    #[must_use]
    pub fn from_alias(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let base = trimmed.split("//").next().unwrap_or(trimmed).trim();
        if let Ok(num) = base.parse::<u32>() {
            return Self::from_ccsid(num);
        }
        let norm: String = base
            .chars()
            .filter(|c| !matches!(c, '-' | '_' | ' ' | ':' | '.'))
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match norm.as_str() {
            "ascii" | "usascii" | "ansix341968" | "iso646us" => Some(Self::Ascii),
            "utf8" => Some(Self::Utf8),
            "utf16le" | "ucs2le" => Some(Self::Utf16Le),
            "utf16" | "utf16be" | "ucs2" | "ucs2be" => Some(Self::Utf16Be),
            "utf32le" | "ucs4le" => Some(Self::Utf32Le),
            "utf32" | "utf32be" | "ucs4" | "ucs4be" => Some(Self::Utf32Be),
            "iso88591" | "latin1" | "cp819" | "ibm819" => Some(Self::Iso8859_1),
            "iso88592" | "latin2" | "cp912" | "ibm912" => Some(Self::Iso8859_2),
            "iso885915" | "latin9" | "cp923" | "ibm923" => Some(Self::Iso8859_15),
            "windows1252" | "cp1252" | "msansi" => Some(Self::Windows1252),
            "cp437" | "ibm437" => Some(Self::Cp437),
            "cp850" | "ibm850" => Some(Self::Cp850),
            "cp858" | "ibm858" => Some(Self::Cp858),
            "ebcdic" | "cp037" | "ibm037" | "cp37" | "ibm37" | "ebcdicus" => Some(Self::Ibm037),
            "cp273" | "ibm273" => Some(Self::Ibm273),
            "cp277" | "ibm277" => Some(Self::Ibm277),
            "cp278" | "ibm278" => Some(Self::Ibm278),
            "cp280" | "ibm280" => Some(Self::Ibm280),
            "cp284" | "ibm284" => Some(Self::Ibm284),
            "cp285" | "ibm285" => Some(Self::Ibm285),
            "cp297" | "ibm297" => Some(Self::Ibm297),
            "cp500" | "ibm500" => Some(Self::Ibm500),
            "cp1047" | "ibm1047" => Some(Self::Ibm1047),
            "cp1140" | "ibm1140" => Some(Self::Ibm1140),
            "shiftjis" | "sjis" | "cp932" | "ms932" | "windows31j" => Some(Self::ShiftJisCp932),
            "eucjp" | "cp954" => Some(Self::EucJp),
            "gb18030" | "gbk" | "gb2312" | "cp936" | "cp54936" => Some(Self::Gb18030),
            "big5" | "cp950" => Some(Self::Big5),
            _ => None,
        }
    }

    /// Returns `true` when this codepage belongs to the IBM EBCDIC single-byte family.
    #[must_use]
    pub const fn is_ebcdic(self) -> bool {
        matches!(
            self,
            Self::Ibm037
                | Self::Ibm273
                | Self::Ibm277
                | Self::Ibm278
                | Self::Ibm280
                | Self::Ibm284
                | Self::Ibm285
                | Self::Ibm297
                | Self::Ibm500
                | Self::Ibm1047
                | Self::Ibm1140
        )
    }

    /// Returns `true` when characters in this encoding may span more than 1 byte (`UTF-*`, `Shift_JIS`, `EUC-JP`, `GB18030`, `Big5`).
    #[must_use]
    pub const fn is_multibyte(self) -> bool {
        matches!(
            self,
            Self::Utf8
                | Self::Utf16Le
                | Self::Utf16Be
                | Self::Utf32Le
                | Self::Utf32Be
                | Self::ShiftJisCp932
                | Self::EucJp
                | Self::Gb18030
                | Self::Big5
        )
    }
}

/// LLVM runtime sanitizer instrumentation kind (`-fsanitize=address` / `-fsanitize=undefined`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SanitizerKind {
    /// `AddressSanitizer` (`-fsanitize=address`, memory out-of-bounds & use-after-free checks).
    Address = 0,
    /// `UndefinedBehaviorSanitizer` (`-fsanitize=undefined`, trap/bounds checks).
    Undefined = 1,
}

/// Compact bitset tracking active [`SanitizerKind`] instrumentations requested on the compiler CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SanitizerSet {
    /// Bitmask indexed by `SanitizerKind as u8`.
    bits: u8,
}

impl SanitizerSet {
    /// Empty sanitizer set (`No sanitizers active`).
    pub const NONE: Self = Self { bits: 0 };

    /// Computes the single-bit mask for `kind`.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] variant.
    #[must_use]
    const fn mask(kind: SanitizerKind) -> u8 {
        1_u8 << (kind as u8)
    }

    /// Returns `true` if no sanitizers are enabled.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Returns `true` if `kind` is active in this set.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] to test.
    #[must_use]
    pub const fn contains(self, kind: SanitizerKind) -> bool {
        (self.bits & Self::mask(kind)) != 0
    }

    /// Enables `kind` in this set.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] to enable.
    pub const fn enable(&mut self, kind: SanitizerKind) {
        self.bits |= Self::mask(kind);
    }

    /// Disables `kind` in this set.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`SanitizerKind`] to disable.
    pub const fn disable(&mut self, kind: SanitizerKind) {
        self.bits &= !Self::mask(kind);
    }

    /// Parses and applies `-fsanitize=<csv>` or `-fno-sanitize=<csv>`, returning `Ok(true)` when `flag` is a sanitizer flag.
    ///
    /// # Arguments
    ///
    /// * `flag` - Candidate CLI flag string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `<csv>` is empty or names an unsupported sanitizer.
    pub fn apply_cli_flag(&mut self, flag: &str) -> Result<bool> {
        let (enable, csv) = if let Some(rest) = flag.strip_prefix("-fsanitize=") {
            (true, rest)
        } else if let Some(rest) = flag.strip_prefix("-fno-sanitize=") {
            (false, rest)
        } else {
            return Ok(false);
        };
        if csv.trim().is_empty() {
            return Err(CoblangError::InvalidCli {
                message: format!("empty sanitizer list in `{flag}`"),
            });
        }
        for tok in csv.split(',') {
            let trimmed = tok.trim();
            if trimmed == "all" && !enable {
                self.bits = 0;
                continue;
            }
            let kind = match trimmed {
                "address" => SanitizerKind::Address,
                "undefined" => SanitizerKind::Undefined,
                _ => {
                    return Err(CoblangError::InvalidCli {
                        message: format!(
                            "unsupported sanitizer `{trimmed}` in `{flag}` (expected `address` or `undefined`)"
                        ),
                    });
                }
            };
            if enable {
                self.enable(kind);
            } else {
                self.disable(kind);
            }
        }
        Ok(true)
    }
}

/// Micro Focus `$SET SSRANGE` / `$SET NOSSRANGE` reference-modification and subscript bounds-checking level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsrangeMode {
    /// `$SET NOSSRANGE`: bounds checking disabled.
    #[default]
    Off,
    /// `$SET SSRANGE"1"`: subscript/ODO bounds checked; reference modification rejects `len <= 0` while allowing group overflow.
    Level1,
    /// `$SET SSRANGE` / `$SET SSRANGE"2"`: strict reference modification (`offset >= 1`, `len >= 1`, `offset + len - 1 <= max_len`).
    Level2,
    /// `$SET SSRANGE"3"`: strict reference modification allowing zero-length slices (`len >= 0`, `offset + len - 1 <= max_len`).
    Level3,
}

impl SsrangeMode {
    /// Parses an unquoted `$SET SSRANGE` option value (`"1"`, `"2"`, or `"3"`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Trimmed, unquoted option string following `$SET SSRANGE`.
    #[must_use]
    pub fn parse_directive_option(raw: &str) -> Option<Self> {
        match raw.trim() {
            "1" => Some(Self::Level1),
            "2" => Some(Self::Level2),
            "3" => Some(Self::Level3),
            _ => None,
        }
    }
}

/// Link-Time Optimization (`LTO`) pipeline stage classification for [`CoblangError::LtoPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LtoPipelineStage {
    /// Pre-link LLVM New Pass Manager bitcode optimization pipeline (`"pre-link-passes"`).
    PreLinkPasses,
    /// Bitcode module summary and object serialization (`"bitcode-write"`).
    BitcodeWrite,
    /// Cross-module `lld` LTO link stage (`"lld-link"`).
    LldLink,
}

impl LtoPipelineStage {
    /// Returns the canonical diagnostic slug for this LTO pipeline stage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreLinkPasses => "pre-link-passes",
            Self::BitcodeWrite => "bitcode-write",
            Self::LldLink => "lld-link",
        }
    }
}

impl core::fmt::Display for LtoPipelineStage {
    /// Formats this LTO pipeline stage via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured markup payload format classification for [`CoblangError::XmlJsonProcess`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkupFormatKind {
    /// ISO COBOL `XML PARSE` / `XML GENERATE` (`"XML"`).
    Xml,
    /// ISO COBOL `JSON PARSE` / `JSON GENERATE` (`"JSON"`).
    Json,
}

impl MarkupFormatKind {
    /// Returns `"XML"` or `"JSON"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xml => "XML",
            Self::Json => "JSON",
        }
    }
}

impl core::fmt::Display for MarkupFormatKind {
    /// Formats this markup format via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Embedded host precompiler statement family for [`CoblangError::ExecPreprocess`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExecStatementKind {
    /// Embedded `EXEC SQL ... END-EXEC` block (`"EXEC SQL"`).
    Sql,
    /// Embedded `EXEC CICS ... END-EXEC` block (`"EXEC CICS"`).
    Cics,
}

impl ExecStatementKind {
    /// Returns `"EXEC SQL"` or `"EXEC CICS"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sql => "EXEC SQL",
            Self::Cics => "EXEC CICS",
        }
    }
}

impl core::fmt::Display for ExecStatementKind {
    /// Formats this embedded statement family via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// External compiler, runtime, or timing binary role for [`CoblangError::BenchmarkToolMissing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BenchmarkToolRole {
    /// Primary `coblang` compiler under benchmark (`"coblang"`).
    Coblang,
    /// `GnuCOBOL` oracle compiler (`"cobc"`).
    Cobc,
    /// GCC COBOL oracle compiler (`"gcobol"`).
    Gcobol,
    /// Either `GnuCOBOL` (`cobc`) or GCC COBOL (`gcobol`) when at least one oracle is required (`"cobc|gcobol"`).
    CobcOrGcobol,
    /// `hyperfine` statistical benchmark harness (`"hyperfine"`).
    Hyperfine,
    /// `wasmtime` WebAssembly runtime (`"wasmtime"`).
    Wasmtime,
    /// Binaryen `wasm-opt` WebAssembly optimizer (`"wasm-opt"`).
    WasmOpt,
}

impl BenchmarkToolRole {
    /// Returns the canonical CLI tool role identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coblang => "coblang",
            Self::Cobc => "cobc",
            Self::Gcobol => "gcobol",
            Self::CobcOrGcobol => "cobc|gcobol",
            Self::Hyperfine => "hyperfine",
            Self::Wasmtime => "wasmtime",
            Self::WasmOpt => "wasm-opt",
        }
    }
}

impl core::fmt::Display for BenchmarkToolRole {
    /// Formats this benchmark tool role via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Performance ratchet metric category for [`CoblangError::BenchmarkRegressionExceeded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BenchmarkRegressionMetric {
    /// Individual workload runtime ratio ceiling (`"workload-ratio"`).
    WorkloadRatio,
    /// Geometric-mean runtime ratio ceiling (`"geomean-ratio"`).
    GeomeanRatio,
    /// Aggregate wall-time ratio ceiling (`"total-ratio"`).
    TotalRatio,
    /// `-O3` vs `-O2` non-regression ratio (`"o3-vs-o2"`).
    O3VsO2,
    /// WebAssembly `-O3` JIT vs `-O2` JIT non-regression ratio (`"wasm-o3-jit-vs-o2"`).
    WasmO3JitVsO2,
    /// WebAssembly `-O3` AOT vs `-O2` JIT non-regression ratio (`"wasm-o3-aot-vs-o2"`).
    WasmO3AotVsO2,
    /// `-Oz` WebAssembly code-size ceiling (`"wasm-oz-bytes"`).
    WasmOzBytes,
}

impl BenchmarkRegressionMetric {
    /// Returns the canonical metric identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkloadRatio => "workload-ratio",
            Self::GeomeanRatio => "geomean-ratio",
            Self::TotalRatio => "total-ratio",
            Self::O3VsO2 => "o3-vs-o2",
            Self::WasmO3JitVsO2 => "wasm-o3-jit-vs-o2",
            Self::WasmO3AotVsO2 => "wasm-o3-aot-vs-o2",
            Self::WasmOzBytes => "wasm-oz-bytes",
        }
    }
}

impl core::fmt::Display for BenchmarkRegressionMetric {
    /// Formats this benchmark regression metric via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Probed Windows/MSVC toolchain component for [`CoblangError::MsvcToolchainDiscovery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsvcDiscoveryComponent {
    /// Target architecture validation (`"arch"`).
    Arch,
    /// Visual Studio `vswhere.exe` locator (`"vswhere"`).
    VsWhere,
    /// Visual C++ `VC/Tools/MSVC` installation (`"vc-tools"`).
    VcTools,
    /// Windows 10/11 SDK Universal CRT & `um` libraries (`"windows-sdk-ucrt"`).
    WindowsSdkUcrt,
    /// PE/COFF linker (`lld-link.exe` / `link.exe`, `"linker"`).
    Linker,
    /// C/C++ companion compiler (`cl.exe` / `clang-cl.exe`, `"cl"`).
    Cl,
}

impl MsvcDiscoveryComponent {
    /// Returns the canonical component identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arch => "arch",
            Self::VsWhere => "vswhere",
            Self::VcTools => "vc-tools",
            Self::WindowsSdkUcrt => "windows-sdk-ucrt",
            Self::Linker => "linker",
            Self::Cl => "cl",
        }
    }
}

impl core::fmt::Display for MsvcDiscoveryComponent {
    /// Formats this MSVC discovery component via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// WASI Preview 2 component packaging stage for [`CoblangError::WasmComponentPackaging`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmComponentStage {
    /// Locating `wasm-tools` binary (`"tool-locate"`).
    ToolLocate,
    /// Spawning `wasm-tools` subprocess (`"tool-spawn"`).
    ToolSpawn,
    /// Locating WASI Preview 1->2 adapter `.wasm` (`"adapter-locate"`).
    AdapterLocate,
    /// Embedding WIT custom section via `wasm-tools component embed` (`"wit-embed"`).
    WitEmbed,
    /// Building component via `wasm-tools component new` (`"component-new"`).
    ComponentNew,
}

impl WasmComponentStage {
    /// Returns the canonical packaging stage slug.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolLocate => "tool-locate",
            Self::ToolSpawn => "tool-spawn",
            Self::AdapterLocate => "adapter-locate",
            Self::WitEmbed => "wit-embed",
            Self::ComponentNew => "component-new",
        }
    }
}

impl core::fmt::Display for WasmComponentStage {
    /// Formats this WASI component stage via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// MLIR dialect verification stage for [`CoblangError::MlirVerification`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MlirVerifyStage {
    /// Builtin MLIR module structural verifier (`"cobol.builtin"`).
    BuiltinModule,
    /// `cobol.*` dialect operation name lookup (`"cobol.dialect"`).
    DialectLookup,
    /// `cobol.*` operation arity, attribute, or region schema check (`"cobol.operation"`).
    DialectOperation,
    /// `cobol.storage` hexadecimal initializer decoding (`"cobol.storage"`).
    StorageHexInit,
    /// `cobol.*` `OperationBuilder` construction check (`"cobol.op_build"`).
    OperationBuild,
    /// Post-pass or lowering invariant check (`"cobol.pass"`).
    PassInvariant,
}

impl MlirVerifyStage {
    /// Returns the canonical MLIR verification stage label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BuiltinModule => "cobol.builtin",
            Self::DialectLookup => "cobol.dialect",
            Self::DialectOperation => "cobol.operation",
            Self::StorageHexInit => "cobol.storage",
            Self::OperationBuild => "cobol.op_build",
            Self::PassInvariant => "cobol.pass",
        }
    }
}

impl core::fmt::Display for MlirVerifyStage {
    /// Formats this MLIR verification stage via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// HIR construct classification for [`CoblangError::HirLowering`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirConstructKind {
    /// Whole `HirModule` compilation group (`"HirModule"`).
    HirModule,
    /// AST-to-HIR compilation group lowering (`"lower_compilation_group"`).
    CompilationGroup,
    /// `MOVE CORRESPONDING` group-item lowering (`"MOVE CORRESPONDING"`).
    MoveCorresponding,
    /// Single `PROGRAM-ID` / `FUNCTION-ID` unit (`"ProgramUnit"`).
    ProgramUnit,
}

impl HirConstructKind {
    /// Returns the canonical HIR construct label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HirModule => "HirModule",
            Self::CompilationGroup => "lower_compilation_group",
            Self::MoveCorresponding => "MOVE CORRESPONDING",
            Self::ProgramUnit => "ProgramUnit",
        }
    }
}

impl core::fmt::Display for HirConstructKind {
    /// Formats this HIR construct via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// MLIR C-API IR construction locus for [`CoblangError::MlirIrBuild`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MlirBuildConstruct {
    /// `cf.switch` operation builder (`"cf.switch"`).
    CfSwitch,
    /// `DenseElementsAttribute::new` (`"DenseElementsAttribute::new"`).
    DenseElementsAttributeNew,
    /// `DenseI32ArrayAttribute::element` (`"DenseI32ArrayAttribute::element"`).
    DenseI32ArrayAttributeElement,
    /// `DenseI32ArrayAttribute::try_from` (`"DenseI32ArrayAttribute::try_from"`).
    DenseI32ArrayAttributeTryFrom,
    /// `IntegerAttribute::try_from` (`"IntegerAttribute::try_from"`).
    IntegerAttributeTryFrom,
    /// `StringAttribute::try_from` (`"StringAttribute::try_from"`).
    StringAttributeTryFrom,
    /// `BlockLike::argument` (`"BlockLike::argument"`).
    BlockArgument,
    /// `OperationBuilder::build` (`"OperationBuilder::build"`).
    OperationBuilderBuild,
    /// `OperationLike::attribute` (`"OperationLike::attribute"`).
    OperationAttribute,
    /// `OperationLike::operand` (`"OperationLike::operand"`).
    OperationOperand,
    /// `OperationLike::region` (`"OperationLike::region"`).
    OperationRegion,
    /// `OperationLike::result` (`"OperationLike::result"`).
    OperationResult,
    /// `Attribute::parse` (`"Attribute::parse"`).
    AttributeParse,
    /// `Module::parse` (`"Module::parse"`).
    ModuleParse,
    /// `Type::parse` (`"Type::parse"`).
    TypeParse,
}

impl MlirBuildConstruct {
    /// Returns the canonical MLIR builder construct identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CfSwitch => "cf.switch",
            Self::DenseElementsAttributeNew => "DenseElementsAttribute::new",
            Self::DenseI32ArrayAttributeElement => "DenseI32ArrayAttribute::element",
            Self::DenseI32ArrayAttributeTryFrom => "DenseI32ArrayAttribute::try_from",
            Self::IntegerAttributeTryFrom => "IntegerAttribute::try_from",
            Self::StringAttributeTryFrom => "StringAttribute::try_from",
            Self::BlockArgument => "BlockLike::argument",
            Self::OperationBuilderBuild => "OperationBuilder::build",
            Self::OperationAttribute => "OperationLike::attribute",
            Self::OperationOperand => "OperationLike::operand",
            Self::OperationRegion => "OperationLike::region",
            Self::OperationResult => "OperationLike::result",
            Self::AttributeParse => "Attribute::parse",
            Self::ModuleParse => "Module::parse",
            Self::TypeParse => "Type::parse",
        }
    }
}

impl core::fmt::Display for MlirBuildConstruct {
    /// Formats this MLIR build construct via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Exact decimal, BCD, or floating-point operation category for [`CoblangError::DecimalDomain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecimalOpKind {
    /// Binary integer (`COMP` / `COMP-4` / `COMP-5`) layout or decoding (`"binary-codec"`).
    BinaryCodec,
    /// Packed BCD (`COMP-3` / `PACKED-DECIMAL`) decoding (`"packed-codec"`).
    PackedCodec,
    /// Zoned `USAGE DISPLAY` overpunch decoding (`"zoned-codec"`).
    ZonedCodec,
    /// IEEE / IBM HFP binary float (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`) conversion (`"float-binary-codec"`).
    FloatBinaryCodec,
    /// IEEE 754-2008 BID/DPD decimal float (`FLOAT-DECIMAL-16` / `FLOAT-DECIMAL-34`) conversion (`"float-decimal-codec"`).
    FloatDecimalCodec,
    /// `FixedDecimal` construction or precision check (`"fixed-decimal-construct"`).
    FixedDecimalConstruct,
    /// `FixedDecimal` ASCII literal parsing (`"fixed-decimal-parse"`).
    FixedDecimalParse,
    /// `FixedDecimal` scale alignment or rounding (`"fixed-decimal-rescale"`).
    FixedDecimalRescale,
    /// Division or remainder (`DIVIDE` / `checked_div`, `"divide"`).
    Divide,
    /// Power-of-10 or exponentiation (`"power"`).
    Power,
    /// Wide integer digit parsing (`"wide-int-parse"`).
    WideIntParse,
    /// Numeric `MOVE` conversion (`"move-numeric"`).
    MoveNumeric,
    /// Numeric `DISPLAY` formatting (`"format-display"`).
    FormatDisplay,
    /// Runtime `DecimalEvalStack` push, pop, or store (`"decimal-eval-stack"`).
    EvalStack,
    /// `INITIALIZE ... REPLACING` numeric conversion (`"initialize-replacing"`).
    InitializeReplacing,
    /// Compile-time decimal constant folding (`"constant-fold"`).
    ConstantFold,
}

impl DecimalOpKind {
    /// Returns the canonical decimal operation slug.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BinaryCodec => "binary-codec",
            Self::PackedCodec => "packed-codec",
            Self::ZonedCodec => "zoned-codec",
            Self::FloatBinaryCodec => "float-binary-codec",
            Self::FloatDecimalCodec => "float-decimal-codec",
            Self::FixedDecimalConstruct => "fixed-decimal-construct",
            Self::FixedDecimalParse => "fixed-decimal-parse",
            Self::FixedDecimalRescale => "fixed-decimal-rescale",
            Self::Divide => "divide",
            Self::Power => "power",
            Self::WideIntParse => "wide-int-parse",
            Self::MoveNumeric => "move-numeric",
            Self::FormatDisplay => "format-display",
            Self::EvalStack => "decimal-eval-stack",
            Self::InitializeReplacing => "initialize-replacing",
            Self::ConstantFold => "constant-fold",
        }
    }
}

impl core::fmt::Display for DecimalOpKind {
    /// Formats this decimal operation category via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// WIT interface generation construct category for [`CoblangError::WitGeneration`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WitConstructKind {
    /// WIT identifier sanitization (`"IDENTIFIER"`).
    Identifier,
    /// HIR module unit discovery (`"MODULE"`).
    Module,
    /// WIT `package namespace:name` header (`"PACKAGE"`).
    Package,
    /// COBOL `LINKAGE SECTION` item mapping (`"LINKAGE SECTION"`).
    LinkageSection,
    /// `PROCEDURE DIVISION USING` parameter mapping (`"PROCEDURE USING"`).
    ProcedureUsing,
    /// `PROCEDURE DIVISION RETURNING` value mapping (`"PROCEDURE RETURNING"`).
    ProcedureReturning,
    /// `FUNCTION-ID` `RETURNING` value mapping (`"FUNCTION RETURNING"`).
    FunctionReturning,
    /// Group `01`/nested record child mapping (`"GROUP RECORD"`).
    GroupRecord,
}

impl WitConstructKind {
    /// Returns the canonical WIT construct label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identifier => "IDENTIFIER",
            Self::Module => "MODULE",
            Self::Package => "PACKAGE",
            Self::LinkageSection => "LINKAGE SECTION",
            Self::ProcedureUsing => "PROCEDURE USING",
            Self::ProcedureReturning => "PROCEDURE RETURNING",
            Self::FunctionReturning => "FUNCTION RETURNING",
            Self::GroupRecord => "GROUP RECORD",
        }
    }
}

impl core::fmt::Display for WitConstructKind {
    /// Formats this WIT construct category via [`Self::as_str`].
    ///
    /// # Arguments
    ///
    /// * `f` - Destination formatter.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}
