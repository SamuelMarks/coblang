//! Shared strongly-typed domain model, arena/span/bound newtypes, manifest codec, and unified error enum for `coblang`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Validated COBOL level numbers, numeric precision bounds, exit codes, and `FILE STATUS` types.
pub mod bounds;
/// Strongly-typed compiler modes, dialects, capabilities, and taxonomy tags.
pub mod domain;
/// Single unified `derive_more` error enumeration (`CoblangError`) and `Result<T>` alias.
pub mod error;
/// Strongly-typed error context payloads (`SourceLocus`, `TargetTriple`, `ProcessExitStatus`).
pub mod error_context;
/// Configurable host wall-clock hook and panic-free freestanding WebAssembly epoch fallback.
pub mod host_clock;
/// Strongly-typed arena, file, scope, and symbol handles.
pub mod ids;
/// Deterministic line-oriented test manifest bundle encoder and decoder.
pub mod manifest;
/// Byte-exact source spans and 1-based line/column location types.
pub mod span;

pub use bounds::{
    CleanPagePoolCapacity, CobolExitCode, DecimalOutlineDigitThreshold, DigitCount, FileStatusCode,
    FileStatusKind, IoSlabCapacity, LevelNumber, PackedByteLen, RecordLockSlotOffset,
    ResourceLimitKind, ScaleFactor, SpeedupRatioCeiling, StackReserveBytes, WalGeneration,
    WasmMemoryPages,
};
pub use domain::{
    BenchmarkRegressionMetric, BenchmarkToolRole, CCompilerFlavor, Capability, CodepageId,
    CompilationMode, DebugInfoFormat, DecimalOpKind, DiagnosticSeverity, Dialect, DriverFlavor,
    ExecStatementKind, FeatureTag, FileLockBatchHint, HirConstructKind, LinkerFlavor,
    LlvmPassPipelinePreset, LlvmToolchainVersion, LtoMode, LtoPipelineStage, MarkupFormatKind,
    MlirBuildConstruct, MlirVerifyStage, MsvcCrtLinkage, MsvcDiscoveryComponent, NistModule,
    OptimizationLevel, PointerByteWidth, RuntimeLinkStrategy, SanitizerKind, SanitizerSet,
    SourceFormat, SsrangeMode, StandardEra, StorageLinkageScope, SuiteId, TargetArch,
    TargetCpuSpec, TargetDataModel, TargetEndianness, TargetObjectFormat, TargetOsFamily,
    TestOutcome, TextEncoding, WasmComponentStage, WasmExecutionModel, WasmFeatureProfile,
    WasmFeatureSet, WasmOptMode, WasmSubtargetFeature, WasmTargetTripleKind, WitConstructKind,
};
pub use error::{CoblangError, Result};
pub use error_context::{ProcessExitStatus, SourceLocus, TargetTriple};
pub use host_clock::{
    DEFAULT_FREESTANDING_UNIX_SECS, HostEnvLookupFn, HostUnixClockFn,
    current_process_id_or_sandbox, current_unix_timestamp_utc, host_env_var,
    next_freestanding_fallback_timestamp, register_host_env_lookup, register_host_unix_clock,
    reset_freestanding_fallback_counter, resolve_wasm_temp_dir_with, resolve_wasm_virtual_pid,
    set_static_unix_clock_override, set_wasm_virtual_pid_override, temp_dir_or_wasi_fallback,
};
pub use ids::{
    DataItemId, ExpansionId, FileConnectorId, FileId, ProcedureId, ProgramUnitId, ReportId,
    ScopeId, SymbolId,
};
pub use manifest::{
    CompileCSpec, CompileCobolSpec, ExpectedDiagnostic, OutputMatcher, Provenance, RunBinarySpec,
    TestManifest, TestStep, WorkspaceFile, decode_manifest_bundle, encode_manifest_bundle,
    hex_decode, hex_decode_utf8, hex_encode,
};
pub use span::{ByteLength, ByteOffset, ColumnNumber, LineNumber, ResolvedLocation, SourceSpan};
