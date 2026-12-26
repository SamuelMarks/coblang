//! Strongly-typed compiler modes, dialects, capabilities, and taxonomy tags for `coblang`.

/// Dialect, 10-standard era, capability, feature-tag, and NIST CCVS-85 taxonomy models.
pub mod dialect_era;
/// Text/codepage encodings, sanitizers, and compiler/runtime/benchmark error-domain enums.
pub mod runtime_and_bench;
/// LLVM 20/23 toolchains, target triples/architectures, linkers, LTO, and WebAssembly profiles.
pub mod target_wasm;

use crate::error::{CoblangError, Result};

pub use dialect_era::{Capability, Dialect, FeatureTag, NistModule, StandardEra};
pub use runtime_and_bench::{
    BenchmarkRegressionMetric, BenchmarkToolRole, CodepageId, DecimalOpKind, ExecStatementKind,
    FileLockBatchHint, HirConstructKind, LtoPipelineStage, MarkupFormatKind, MlirBuildConstruct,
    MlirVerifyStage, MsvcDiscoveryComponent, SanitizerKind, SanitizerSet, TextEncoding,
    WasmComponentStage, WitConstructKind,
};
pub use target_wasm::{
    CCompilerFlavor, DebugInfoFormat, LinkerFlavor, LlvmPassPipelinePreset, LlvmToolchainVersion,
    LtoMode, MsvcCrtLinkage, PointerByteWidth, RuntimeLinkStrategy, StorageLinkageScope,
    TargetArch, TargetCpuSpec, TargetDataModel, TargetEndianness, TargetObjectFormat,
    TargetOsFamily, WasmExecutionModel, WasmFeatureProfile, WasmFeatureSet, WasmOptMode,
    WasmSubtargetFeature, WasmTargetTripleKind,
};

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
