//! Shared strongly-typed domain model, arena/span/bound newtypes, manifest codec, and unified error enum for `coblang`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Validated COBOL level numbers, numeric precision bounds, exit codes, and `FILE STATUS` types.
pub mod bounds;
/// Strongly-typed compiler modes, dialects, capabilities, and taxonomy tags.
pub mod domain;
/// Single unified `derive_more` error enumeration (`CoblangError`) and `Result<T>` alias.
pub mod error;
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
    CCompilerFlavor, Capability, CodepageId, CompilationMode, DebugInfoFormat, DiagnosticSeverity,
    Dialect, DriverFlavor, FeatureTag, FileLockBatchHint, LinkerFlavor, LlvmPassPipelinePreset,
    LlvmToolchainVersion, LtoMode, MsvcCrtLinkage, NistModule, OptimizationLevel, PointerByteWidth,
    RuntimeLinkStrategy, SanitizerKind, SanitizerSet, SourceFormat, StandardEra,
    StorageLinkageScope, SuiteId, TargetArch, TargetCpuSpec, TargetDataModel, TargetEndianness,
    TargetObjectFormat, TargetOsFamily, TestOutcome, TextEncoding, WasmExecutionModel,
    WasmFeatureProfile, WasmFeatureSet, WasmOptMode, WasmSubtargetFeature, WasmTargetTripleKind,
};
pub use error::{CoblangError, Result};
pub use host_clock::{
    DEFAULT_FREESTANDING_UNIX_SECS, HostUnixClockFn, current_process_id_or_sandbox,
    current_unix_timestamp_utc, next_freestanding_fallback_timestamp, register_host_unix_clock,
    reset_freestanding_fallback_counter, resolve_wasm_temp_dir_with,
    set_static_unix_clock_override, temp_dir_or_wasi_fallback,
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
