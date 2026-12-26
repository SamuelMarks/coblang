//! Unified error enumeration for all `coblang` compiler, runtime, runner, and importer crates.

#![deny(clippy::indexing_slicing)]

use std::path::PathBuf;

use derive_more::{Display, Error, From};

use crate::bounds::{FileStatusCode, ResourceLimitKind};
use crate::domain::{
    BenchmarkRegressionMetric, BenchmarkToolRole, DebugInfoFormat, DecimalOpKind,
    ExecStatementKind, FeatureTag, HirConstructKind, LtoMode, LtoPipelineStage, MarkupFormatKind,
    MlirBuildConstruct, MlirVerifyStage, MsvcCrtLinkage, MsvcDiscoveryComponent, TextEncoding,
    WasmComponentStage, WasmTargetTripleKind, WitConstructKind,
};
use crate::error_context::{ProcessExitStatus, SourceLocus, TargetTriple};
use crate::span::{ColumnNumber, LineNumber};

/// Unified result alias returning [`CoblangError`] on failure.
pub type Result<T> = core::result::Result<T, CoblangError>;

/// Single workspace-wide error enumeration covering frontend, MLIR/LLVM, runtime, CLI, and harness failures.
#[derive(Debug, Display, Error, From)]
pub enum CoblangError {
    /// Standard I/O failure encountered while reading or writing workspace artifacts.
    #[display("I/O error: {_0}")]
    #[from]
    Io(std::io::Error),
    /// Invalid command-line argument or unsupported flag combination.
    #[display("invalid CLI usage: {message}")]
    #[from(ignore)]
    InvalidCli {
        /// Human-readable description of the CLI error.
        message: String,
    },
    /// Malformed serialized test manifest or expectation entry.
    #[display("manifest format error at line {line}: {message}")]
    #[from(ignore)]
    ManifestFormat {
        /// Validated one-based line number in the manifest text where parsing failed.
        line: LineNumber,
        /// Human-readable description of the format violation.
        message: String,
    },
    /// Invalid regular expression encountered in a test directive or diagnostic matcher.
    #[display("invalid regex `{pattern}`: {reason}")]
    #[from(ignore)]
    InvalidRegex {
        /// Regular expression pattern string that failed to compile.
        pattern: String,
        /// Underlying regex parser failure message.
        reason: String,
    },
    /// Parse failure while importing an upstream test file (`cobol.dg`, `.at`, or `newcob.val`).
    #[display("importer parse error in `{}`:{line}: {message}", source_file.display())]
    #[from(ignore)]
    ImportParse {
        /// Path of the upstream file being imported.
        source_file: PathBuf,
        /// Validated one-based line number in the upstream file.
        line: LineNumber,
        /// Human-readable description of the parse error.
        message: String,
    },
    /// Process execution or sandbox error inside the test runner.
    #[display("runner execution error for `{test_id}`: {message}")]
    #[from(ignore)]
    RunnerExecution {
        /// Canonical identifier of the test case being executed.
        test_id: String,
        /// Human-readable description of the execution failure.
        message: String,
    },
    /// Expectation ratchet failure (`PASS` regression, crash, or unexpected `XPASS`).
    #[display("ratchet violation: {summary}")]
    #[from(ignore)]
    RatchetViolation {
        /// Summary of all expectation regressions or unexpected passes.
        summary: String,
    },
    /// Malformed `.conf` dialect configuration file or `-cb_conf=` override.
    #[display("dialect configuration error in `{}`:{line}: {message}", path.display())]
    #[from(ignore)]
    ConfigLoad {
        /// Configuration file path or `"<cli>"`.
        path: PathBuf,
        /// Validated one-based line number inside `path`.
        line: LineNumber,
        /// Detailed failure description.
        message: String,
    },
    /// Invalid source or runtime character-encoding byte sequence.
    #[display(
        "character encoding error ({}) at byte {byte_offset}: {message}",
        encoding.to_token()
    )]
    #[from(ignore)]
    EncodingConversion {
        /// Active character set configuration.
        encoding: TextEncoding,
        /// Zero-based byte offset where decoding/encoding failed.
        byte_offset: usize,
        /// Detailed conversion failure message.
        message: String,
    },
    /// Preprocessor failure (unclosed continuation, missing/recursive `COPY`, or invalid CDF directive).
    #[display("{}:{line}:{column}: error: {message}", file.display())]
    #[from(ignore)]
    PreprocessError {
        /// Source or copybook file path.
        file: PathBuf,
        /// Validated one-based line number.
        line: LineNumber,
        /// Validated one-based column number.
        column: ColumnNumber,
        /// Preprocessor error description.
        message: String,
    },
    /// One or more hard semantic, type, or storage-layout errors halted compilation.
    #[display("semantic validation failed with {diagnostic_count} error(s): {first_message}")]
    #[from(ignore)]
    SemanticError {
        /// Total number of hard error diagnostics emitted.
        diagnostic_count: usize,
        /// Message text of the first emitted hard error.
        first_message: String,
    },
    /// Domain newtype smart-constructor validation failure.
    #[display("invalid {domain_type} value `{value}`: {reason}")]
    #[from(ignore)]
    InvalidDomainValue {
        /// Name of the domain newtype (`LevelNumber`, `DigitCount`, `LineNumber`, etc.).
        domain_type: &'static str,
        /// Rejected input representation.
        value: String,
        /// Violated domain invariant explanation.
        reason: String,
    },
    /// AST-to-HIR desugaring or canonicalization failure.
    #[display("HIR lowering error for `{construct}` at {location}: {message}")]
    #[from(ignore)]
    HirLowering {
        /// Strongly-typed HIR construct being lowered.
        construct: HirConstructKind,
        /// Strongly-typed `file:line:column` source locus.
        location: SourceLocus,
        /// Detailed lowering failure explanation.
        message: String,
    },
    /// Custom `cobol` or `llvm` MLIR module verification failure.
    #[display("MLIR verification failed in stage `{stage}`: {message} ({ir_snippet})")]
    #[from(ignore)]
    MlirVerification {
        /// Strongly-typed MLIR verification stage.
        stage: MlirVerifyStage,
        /// Offending operation or IR excerpt.
        ir_snippet: String,
        /// Verifier diagnostic message.
        message: String,
    },
    /// MLIR `PassManager` optimization or conversion pipeline failure.
    #[display("MLIR pass pipeline `{pass_pipeline}` failed: {message}")]
    #[from(ignore)]
    MlirPassExecution {
        /// Name or textual description of the pass pipeline.
        pass_pipeline: String,
        /// Detailed failure message.
        message: String,
    },
    /// MLIR operation, block, attribute, or module construction/parsing failure.
    #[display("MLIR IR build error in `{construct}`: {message}")]
    #[from(ignore)]
    MlirIrBuild {
        /// Strongly-typed MLIR builder construct.
        construct: MlirBuildConstruct,
        /// Detailed failure explanation.
        message: String,
    },
    /// Unsupported or misconfigured host LLVM/MLIR toolchain version or installation prefix.
    #[display("unsupported LLVM/MLIR toolchain `{requested}`: {reason}")]
    #[from(ignore)]
    UnsupportedToolchain {
        /// Requested or detected toolchain selector or version string.
        requested: String,
        /// Explanation of why the toolchain could not be selected.
        reason: String,
    },
    /// LLVM 20/23 target lookup, data-layout configuration, or machine-code emission failure.
    #[display("LLVM target codegen error for `{triple}`: {message}")]
    #[from(ignore)]
    CodegenTarget {
        /// Strongly-typed LLVM target triple descriptor.
        triple: TargetTriple,
        /// LLVM error message.
        message: String,
    },
    /// System linker invocation failure while producing an executable or shared module.
    #[display(
        "linker `{}` failed (exit {exit_code}): {stderr}",
        linker_bin.display()
    )]
    #[from(ignore)]
    LinkerInvocation {
        /// Invoked linker binary path.
        linker_bin: PathBuf,
        /// Strongly-typed linker subprocess termination status.
        exit_code: ProcessExitStatus,
        /// Captured combined linker diagnostic output (`stdout` + `stderr`).
        stderr: String,
    },
    /// Exact decimal or BCD domain error (division by zero, invalid nibble, invalid exponent).
    #[display("decimal domain error in `{operation}`: {message}")]
    #[from(ignore)]
    DecimalDomain {
        /// Strongly-typed arithmetic or codec operation category.
        operation: DecimalOpKind,
        /// Detailed domain failure explanation.
        message: String,
    },
    /// `PICTURE` editing bytecode compilation or de-editing runtime failure.
    #[display("PICTURE codec error for `{picture}`: {message}")]
    #[from(ignore)]
    PictureCodec {
        /// Raw or canonical `PICTURE` string.
        picture: String,
        /// Detailed failure explanation.
        message: String,
    },
    /// Unhandled COBOL runtime file I/O failure.
    #[display(
        "runtime file I/O error on `{file_name}` (status `{}`): {message}",
        status.as_str()
    )]
    #[from(ignore)]
    RuntimeFileIo {
        /// Logical or physical COBOL file name.
        file_name: String,
        /// Resulting two-character COBOL `FILE STATUS` code.
        status: FileStatusCode,
        /// Detailed I/O error description.
        message: String,
    },
    /// Pure-Rust ISAM B+Tree page corruption, checksum mismatch, or key index violation.
    #[display(
        "ISAM storage error in `{}` (page {page_id}): {message}",
        path.display()
    )]
    #[from(ignore)]
    IsamStorage {
        /// ISAM file path.
        path: PathBuf,
        /// Zero-based B+Tree page identifier.
        page_id: u64,
        /// Detailed storage error description.
        message: String,
    },
    /// `SORT` or `MERGE` session state or external run-spill failure.
    #[display("SORT/MERGE error: {message}")]
    #[from(ignore)]
    SortMerge {
        /// Detailed sort/merge failure message.
        message: String,
    },
    /// `REPORT SECTION` (`INITIATE` / `GENERATE` / `TERMINATE`) state machine violation.
    #[display("report writer error in `{report_name}`: {message}")]
    #[from(ignore)]
    ReportEngine {
        /// Report descriptor (`RD`) name.
        report_name: String,
        /// Detailed protocol or layout error message.
        message: String,
    },

    /// Terminal or headless PTY `SCREEN SECTION` backend error.
    #[display("screen backend error: {message}")]
    #[from(ignore)]
    ScreenBackend {
        /// Detailed terminal/screen error message.
        message: String,
    },

    /// `XML` or `JSON` streaming parser or generator error.
    #[display("{kind} processing error at byte {offset}: {message}")]
    #[from(ignore)]
    XmlJsonProcess {
        /// Strongly-typed markup format (`Xml` or `Json`).
        kind: MarkupFormatKind,
        /// Zero-based byte offset where processing failed.
        offset: usize,
        /// Detailed error message.
        message: String,
    },

    /// Dynamic `CALL` or `cobcrun` shared-module loader failure.
    #[display("dynamic module `{module_name}` load failed (searched {searched_paths}): {message}")]
    #[from(ignore)]
    DynamicModuleLoad {
        /// Requested COBOL program/module identifier.
        module_name: String,
        /// Colon-formatted search path summary.
        searched_paths: String,
        /// Underlying loader error message.
        message: String,
    },

    /// Audited C-ABI boundary guard rejection on a null or misaligned pointer argument.
    #[display("C-ABI symbol `{symbol}` received null or invalid pointer for `{param_name}`")]
    #[from(ignore)]
    AbiNullOrInvalidPointer {
        /// Exported `extern "C"` symbol name.
        symbol: &'static str,
        /// Parameter identifier that failed validation.
        param_name: &'static str,
    },

    /// Language feature not yet lowered during incremental ratchet bring-up (`EXIT_UNIMPLEMENTED = 78`).
    #[display(
        "unimplemented COBOL feature `{}` (`{construct}`) at {location}",
        feature.as_str()
    )]
    #[from(ignore)]
    UnimplementedFeature {
        /// Taxonomy [`FeatureTag`] associated with the construct.
        feature: FeatureTag,
        /// Specific AST/HIR/CLI construct name.
        construct: String,
        /// Strongly-typed `file:line:column` source locus.
        location: SourceLocus,
    },

    /// Deterministic memory/CPU safeguard budget exceeded during compilation or test execution.
    #[display(
        "resource limit `{}` exceeded: observed {observed} > limit {limit}",
        resource.as_str()
    )]
    #[from(ignore)]
    ResourceLimitExceeded {
        /// Specific bounded resource category that tripped.
        resource: ResourceLimitKind,
        /// Configured hard limit ceiling.
        limit: usize,
        /// Observed count or byte length that exceeded `limit`.
        observed: usize,
    },

    /// Required external benchmark compiler or timing binary could not be resolved or calibrated.
    #[display("benchmark prerequisite `{tool}` unavailable: {reason}")]
    #[from(ignore)]
    BenchmarkToolMissing {
        /// Strongly-typed binary or compiler role (`Coblang`, `Cobc`, `Gcobol`, `Hyperfine`, `Wasmtime`, etc.).
        tool: BenchmarkToolRole,
        /// Detailed discovery or `--version` calibration failure reason.
        reason: String,
    },

    /// Compiled benchmark binary exited non-zero or produced divergent `stdout` across compilers.
    #[display("benchmark parity failure on `{workload}`: {details}")]
    #[from(ignore)]
    BenchmarkParityMismatch {
        /// Canonical benchmark workload stem.
        workload: String,
        /// Detailed exit-code or `stdout` comparison mismatch.
        details: String,
    },

    /// Malformed or schema-invalid `hyperfine --export-json` telemetry payload.
    #[display("benchmark JSON parse error in `{context}`: {message}")]
    #[from(ignore)]
    BenchmarkJsonParse {
        /// File path or logical JSON context label.
        context: String,
        /// Detailed schema or numeric scaling failure reason.
        message: String,
    },

    /// Target Markdown report is missing ordered `BENCHMARK_TABLE_START` / `BENCHMARK_TABLE_END` markers or is out of sync.
    #[display(
        "benchmark Markdown marker error in `{}`: {message}",
        path.display()
    )]
    #[from(ignore)]
    BenchmarkMarkdownMarkers {
        /// Target Markdown file path.
        path: PathBuf,
        /// Detailed marker validation or synchronization failure message.
        message: String,
    },

    /// LLVM 20/23 New Pass Manager (`LLVMRunPasses`) middle-end optimization failure.
    #[display("LLVM PassBuilder pipeline `{pipeline}` failed for `{triple}`: {message}")]
    #[from(ignore)]
    LlvmPassBuilderFailure {
        /// Textual LLVM pass pipeline string (e.g. `"default<O2>"`).
        pipeline: String,
        /// Strongly-typed target triple active on the module.
        triple: TargetTriple,
        /// Underlying `LLVMErrorRef` diagnostic message.
        message: String,
    },

    /// Benchmark performance ratchet violation where an observed runtime ratio exceeded its configured ceiling.
    #[display(
        "benchmark regression on `{workload}` ({metric}): observed {observed_ratio} > ceiling {ceiling_ratio}"
    )]
    #[from(ignore)]
    BenchmarkRegressionExceeded {
        /// Strongly-typed checked metric category.
        metric: BenchmarkRegressionMetric,
        /// Benchmark workload identifier or `"TOTAL"`.
        workload: String,
        /// Formatted observed speed ratio or slowdown percentage.
        observed_ratio: String,
        /// Formatted maximum allowed ratio or tolerance ceiling.
        ceiling_ratio: String,
    },

    /// MSVC or Windows SDK toolchain discovery failure (`cl.exe`, `link.exe`, `lld-link.exe`, `ucrt`, `um`).
    #[display("MSVC toolchain discovery failed for `{component}`: {reason}")]
    #[from(ignore)]
    MsvcToolchainDiscovery {
        /// Strongly-typed toolchain component being probed.
        component: MsvcDiscoveryComponent,
        /// Detailed human-readable discovery failure reason.
        reason: String,
    },

    /// Host C/C++ runtime library linkage mismatch (`/MD` vs `/MT`) between Cargo and LLVM/MLIR archives.
    #[display(
        "CRT linkage mismatch in `{}`: expected `{expected_crt}`, detected `{detected_crt}`",
        library_path.display()
    )]
    #[from(ignore)]
    CrtLinkageMismatch {
        /// Expected MSVC runtime linkage (`DynamicMd` or `StaticMt`).
        expected_crt: MsvcCrtLinkage,
        /// Detected LLVM/MLIR runtime setting.
        detected_crt: String,
        /// Probed library directory or archive path.
        library_path: PathBuf,
    },

    /// DWARF v4/v5 or `CodeView`/PDB debug metadata synthesis or verification failure.
    #[display("{format} debug info emission failed for `{target_triple}`: {message}")]
    #[from(ignore)]
    DebugInfoEmission {
        /// Strongly-typed debug metadata format.
        format: DebugInfoFormat,
        /// Strongly-typed active target triple.
        target_triple: TargetTriple,
        /// Underlying LLVM verifier or builder diagnostic.
        message: String,
    },

    /// LLVM bitcode serialization or cross-language `ThinLTO`/`FatLTO` pipeline failure.
    #[display("{mode} LTO failure in stage `{stage}`: {message}")]
    #[from(ignore)]
    LtoPipeline {
        /// Strongly-typed LTO flavor (`Thin` or `Fat`).
        mode: LtoMode,
        /// Strongly-typed LTO pipeline stage.
        stage: LtoPipelineStage,
        /// Detailed diagnostic message.
        message: String,
    },

    /// Malformed or schema-invalid serialized benchmark JSON report encountered during aggregation.
    #[display(
        "invalid benchmark report JSON `{}` at field `{field}`: {message}",
        path.display()
    )]
    #[from(ignore)]
    BenchmarkReportSchema {
        /// Path of the benchmark JSON input.
        path: PathBuf,
        /// JSON property name or structural locus that failed validation.
        field: &'static str,
        /// Detailed validation failure reason.
        message: String,
    },

    /// Multi-platform benchmark matrix is missing required OS/architecture reports or contains duplicates.
    #[display(
        "incomplete benchmark platform matrix: missing [{missing_platforms}], provided [{provided_platforms}]"
    )]
    #[from(ignore)]
    BenchmarkMatrixIncomplete {
        /// Comma-separated canonical platform slugs missing or duplicated.
        missing_platforms: String,
        /// Comma-separated canonical platform slugs supplied on the CLI.
        provided_platforms: String,
    },

    /// Two platform benchmark reports do not contain the exact same ordered `.cob` workload stems.
    #[display(
        "benchmark workload set mismatch on `{platform}`: expected [{expected_stems}], found [{actual_stems}]"
    )]
    #[from(ignore)]
    BenchmarkWorkloadSetMismatch {
        /// Platform slug whose workload stems diverged from the baseline report.
        platform: String,
        /// Comma-separated ordered workload stems from the reference report.
        expected_stems: String,
        /// Comma-separated ordered workload stems observed on `platform`.
        actual_stems: String,
    },

    /// Required WebAssembly runtime sysroot or `libcoblang_rt.a` archive could not be located.
    #[display(
        "WebAssembly sysroot missing for `{}` (searched {searched_paths}): {reason}",
        triple.canonical_triple_str()
    )]
    #[from(ignore)]
    WasmSysrootMissing {
        /// Strongly-typed target WebAssembly triple kind.
        triple: WasmTargetTripleKind,
        /// Formatted list of candidate directories probed during sysroot discovery.
        searched_paths: String,
        /// Human-readable explanation and remediation guidance.
        reason: String,
    },

    /// Malformed or structurally invalid WebAssembly binary module or component header/section.
    #[display(
        "invalid WebAssembly binary `{}` at byte {offset:#x}: {message}",
        path.display()
    )]
    #[from(ignore)]
    WasmBinaryValidation {
        /// Path or label of the `.wasm` artifact.
        path: PathBuf,
        /// Zero-based byte offset where validation failed.
        offset: usize,
        /// Detailed validation diagnostic message.
        message: String,
    },

    /// C-ABI parameter or return-type mismatch between MLIR/LLVM IR declarations and `libcoblang_rt` WASM exports.
    #[display(
        "WebAssembly C-ABI signature mismatch on `{symbol}`: expected `{expected_sig}`, found `{found_sig}`"
    )]
    #[from(ignore)]
    WasmAbiSignatureMismatch {
        /// Exported or imported C-ABI symbol identifier.
        symbol: String,
        /// Expected WebAssembly/LLVM function type signature.
        expected_sig: String,
        /// Observed WebAssembly/LLVM function type signature.
        found_sig: String,
    },

    /// Post-link WebAssembly optimizer (`wasm-opt`) or binary transformer invocation failure.
    #[display(
        "WebAssembly optimizer `{}` failed (exit {exit_code}): {stderr}",
        tool_bin.display()
    )]
    #[from(ignore)]
    WasmOptimizerInvocation {
        /// Invoked optimizer executable path.
        tool_bin: PathBuf,
        /// Strongly-typed subprocess termination status.
        exit_code: ProcessExitStatus,
        /// Captured combined diagnostic output (`stdout` + `stderr`).
        stderr: String,
    },

    /// WASI Preview 2 component embedding or adapter packaging failure.
    #[display("WASI component packaging failed for `{target}` in stage `{stage}`: {message}")]
    #[from(ignore)]
    WasmComponentPackaging {
        /// Target triple or output artifact identifier.
        target: String,
        /// Strongly-typed component pipeline stage.
        stage: WasmComponentStage,
        /// Detailed failure explanation.
        message: String,
    },

    /// WebAssembly Interface Types (`.wit`) synthesis failure for a COBOL compilation unit.
    #[display("WIT interface generation error in `{program_id}` ({construct}): {reason}")]
    #[from(ignore)]
    WitGeneration {
        /// COBOL `PROGRAM-ID` or `FUNCTION-ID` being exported to WIT.
        program_id: String,
        /// Strongly-typed WIT construct category.
        construct: WitConstructKind,
        /// Detailed reason why WIT generation failed.
        reason: String,
    },

    /// Guest execution failure when running a `.wasm` binary inside an external WebAssembly runtime (`wasmtime`).
    #[display(
        "WebAssembly runtime `{}` failed on `{}` (exit {exit_code}): {stderr}",
        runtime_bin.display(),
        module_path.display()
    )]
    #[from(ignore)]
    WasmRuntimeExecution {
        /// Invoked WebAssembly runtime executable path.
        runtime_bin: PathBuf,
        /// Path of the `.wasm` or `.cwasm` artifact executed.
        module_path: PathBuf,
        /// Strongly-typed subprocess termination status.
        exit_code: ProcessExitStatus,
        /// Captured runtime diagnostic output.
        stderr: String,
    },

    /// Corrupt or incompatible transactional WAL journal encountered during `ISAM` recovery or rollback.
    #[display(
        "ISAM WAL journal error on `{}` at frame {frame_index}: {reason}",
        path.display()
    )]
    #[from(ignore)]
    IsamWalJournal {
        /// Journal file path or virtual storage label.
        path: PathBuf,
        /// Zero-based WAL undo frame index (`0` for the journal header).
        frame_index: u64,
        /// Human-readable failure description.
        reason: String,
    },

    /// Operating-system byte-range record lock acquisition or release failure (`fcntl` / `LockFileEx`).
    #[display(
        "OS byte-range record lock failure on `{}` at slot {offset:#x}: {reason}",
        path.display()
    )]
    #[from(ignore)]
    OsRecordLock {
        /// Physical file path targeted by the record lock operation.
        path: PathBuf,
        /// Deterministic 64-bit byte-range slot offset.
        offset: u64,
        /// Underlying OS error explanation.
        reason: String,
    },

    /// Byte-sequence decoding or encoding failure inside the clean-room SBCS/MBCS codepage engine.
    #[display("codepage `{codepage}` conversion failed at byte {byte_offset}: {reason}")]
    #[from(ignore)]
    CodepageConversion {
        /// Canonical codepage label (e.g. `"IBM1140"` or `"Shift_JIS"`).
        codepage: String,
        /// Zero-based byte offset in the input slice where conversion failed.
        byte_offset: usize,
        /// Human-readable conversion error description.
        reason: String,
    },

    /// Unrecognized `-finput-charset`, `-fexec-charset`, or CCSID character encoding identifier.
    #[display("unsupported character encoding `{requested}` ({supported_hint})")]
    #[from(ignore)]
    UnsupportedCodepage {
        /// Raw encoding name or CCSID token supplied by the caller.
        requested: String,
        /// Guidance listing supported codepage families.
        supported_hint: &'static str,
    },

    /// DTD or W3C XML Schema (`XSD`) parse or validation failure during `XML PARSE ... VALIDATING`.
    #[display("XML schema validation error in `{schema_label}` (line {line}): {reason}")]
    #[from(ignore)]
    XmlSchemaValidation {
        /// Schema buffer or external file identifier.
        schema_label: String,
        /// Validated one-based XML/XSD line number.
        line: LineNumber,
        /// Detailed schema syntax or structural violation message.
        reason: String,
    },

    /// Compiled System V (`0x011A`) or ncurses extended (`0x021E`) binary `terminfo` parse error.
    #[display(
        "terminfo entry `{term_name}` invalid at `{}`: {reason}",
        path.display()
    )]
    #[from(ignore)]
    TerminfoDatabase {
        /// `$TERM` terminal type identifier (e.g. `"xterm-256color"`).
        term_name: String,
        /// Probed binary terminfo file path.
        path: PathBuf,
        /// Detailed binary header or section validation failure reason.
        reason: String,
    },

    /// Embedded `EXEC SQL` or `EXEC CICS` preprocessing failure.
    #[display("embedded `{kind}` preprocessing failed at {location}: {reason}")]
    #[from(ignore)]
    ExecPreprocess {
        /// Strongly-typed embedded statement family (`Sql` or `Cics`).
        kind: ExecStatementKind,
        /// Strongly-typed `file:line:column` source locus.
        location: SourceLocus,
        /// Detailed diagnostic or external precompiler failure message.
        reason: String,
    },

    /// Malformed JSON payload, unrecognized option, or invalid buffer handle on a `passglass_*` WASM showcase endpoint.
    #[display("WASM showcase protocol error in `{endpoint}`: {message}")]
    #[from(ignore)]
    WasmShowcaseProtocol {
        /// Canonical `passglass_*` or showcase operation name.
        endpoint: &'static str,
        /// Detailed protocol or schema violation message.
        message: String,
    },

    /// Deterministic instruction fuel ceiling exceeded inside the COBOL HIR step-debugger.
    #[display(
        "HIR debugger step limit exceeded at line {last_line}: executed {observed_steps} steps (limit {max_steps})"
    )]
    #[from(ignore)]
    HirDebuggerLimitExceeded {
        /// Configured maximum instruction step budget.
        max_steps: u64,
        /// Observed step count when execution was halted.
        observed_steps: u64,
        /// Last active 1-based COBOL source line number.
        last_line: LineNumber,
    },

    /// Unknown, expired, or invalid COBOL HIR step-debugger session or command state.
    #[display("invalid HIR debugger session {session_id}: {reason}")]
    #[from(ignore)]
    HirDebuggerInvalidSession {
        /// Numeric debugger session handle (`0` when uninitialized or missing).
        session_id: u64,
        /// Detailed explanation of why the session or command could not proceed.
        reason: String,
    },
}

/// Unit tests for [`CoblangError`].
///
#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
