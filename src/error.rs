//! Unified error enumeration for all `coblang` compiler, runtime, runner, and importer crates.

#![deny(clippy::indexing_slicing)]

use derive_more::{Display, Error, From};

use crate::bounds::{FileStatusCode, ResourceLimitKind};
use crate::domain::{
    BenchmarkRegressionMetric, BenchmarkToolRole, DebugInfoFormat, DecimalOpKind,
    ExecStatementKind, FeatureTag, HirConstructKind, LtoMode, LtoPipelineStage, MarkupFormatKind,
    MlirBuildConstruct, MlirVerifyStage, MsvcCrtLinkage, MsvcDiscoveryComponent, TextEncoding,
    WasmComponentStage, WitConstructKind,
};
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
    #[display("importer parse error in `{source_file}`:{line}: {message}")]
    #[from(ignore)]
    ImportParse {
        /// Path of the upstream file being imported.
        source_file: String,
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
    #[display("dialect configuration error in `{path}`:{line}: {message}")]
    #[from(ignore)]
    ConfigLoad {
        /// Configuration file path or `"<cli>"`.
        path: String,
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
    #[display("{file}:{line}:{column}: error: {message}")]
    #[from(ignore)]
    PreprocessError {
        /// Source or copybook file path.
        file: String,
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
        /// Formatted `file:line:col` location.
        location: String,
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
        /// Target triple string.
        triple: String,
        /// LLVM error message.
        message: String,
    },

    /// System linker invocation failure while producing an executable or shared module.
    #[display("linker `{linker_bin}` failed (exit {exit_code:?}): {stderr}")]
    #[from(ignore)]
    LinkerInvocation {
        /// Invoked linker binary path/name.
        linker_bin: String,
        /// Optional linker exit status code.
        exit_code: Option<i32>,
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
    #[display("ISAM storage error in `{path}` (page {page_id}): {message}")]
    #[from(ignore)]
    IsamStorage {
        /// ISAM file path.
        path: String,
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
        /// Formatted `file:line:col` location.
        location: String,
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
    #[display("benchmark Markdown marker error in `{path}`: {message}")]
    #[from(ignore)]
    BenchmarkMarkdownMarkers {
        /// Target Markdown file path.
        path: String,
        /// Detailed marker validation or synchronization failure message.
        message: String,
    },

    /// LLVM 20/23 New Pass Manager (`LLVMRunPasses`) middle-end optimization failure.
    #[display("LLVM PassBuilder pipeline `{pipeline}` failed for `{triple}`: {message}")]
    #[from(ignore)]
    LlvmPassBuilderFailure {
        /// Textual LLVM pass pipeline string (e.g. `"default<O2>"`).
        pipeline: String,
        /// Target triple active on the module.
        triple: String,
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
        "CRT linkage mismatch in `{library_path}`: expected `{expected_crt}`, detected `{detected_crt}`"
    )]
    #[from(ignore)]
    CrtLinkageMismatch {
        /// Expected MSVC runtime linkage (`DynamicMd` or `StaticMt`).
        expected_crt: MsvcCrtLinkage,
        /// Detected LLVM/MLIR runtime setting.
        detected_crt: String,
        /// Probed library directory or archive path.
        library_path: String,
    },

    /// DWARF v4/v5 or `CodeView`/PDB debug metadata synthesis or verification failure.
    #[display("{format} debug info emission failed for `{target_triple}`: {message}")]
    #[from(ignore)]
    DebugInfoEmission {
        /// Strongly-typed debug metadata format.
        format: DebugInfoFormat,
        /// Active target triple string.
        target_triple: String,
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
    #[display("invalid benchmark report JSON `{path}` at field `{field}`: {message}")]
    #[from(ignore)]
    BenchmarkReportSchema {
        /// Path or identifier of the benchmark JSON input.
        path: String,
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
    #[display("WebAssembly sysroot missing for `{triple}` (searched {searched_paths}): {reason}")]
    #[from(ignore)]
    WasmSysrootMissing {
        /// Target WebAssembly triple string (e.g. `"wasm32-wasip1"`).
        triple: String,
        /// Formatted list of candidate directories probed during sysroot discovery.
        searched_paths: String,
        /// Human-readable explanation and remediation guidance.
        reason: String,
    },

    /// Malformed or structurally invalid WebAssembly binary module or component header/section.
    #[display("invalid WebAssembly binary `{path}` at byte {offset:#x}: {message}")]
    #[from(ignore)]
    WasmBinaryValidation {
        /// Display path or label of the `.wasm` artifact.
        path: String,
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
    #[display("WebAssembly optimizer `{tool_bin}` failed (exit {exit_code:?}): {stderr}")]
    #[from(ignore)]
    WasmOptimizerInvocation {
        /// Invoked optimizer executable path or name.
        tool_bin: String,
        /// Optional subprocess exit code (`None` on signal/spawn failure).
        exit_code: Option<i32>,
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
        "WebAssembly runtime `{runtime_bin}` failed on `{module_path}` (exit {exit_code:?}): {stderr}"
    )]
    #[from(ignore)]
    WasmRuntimeExecution {
        /// Invoked WebAssembly runtime executable path or name.
        runtime_bin: String,
        /// Path of the `.wasm` or `.cwasm` artifact executed.
        module_path: String,
        /// Optional guest/runtime exit code.
        exit_code: Option<i32>,
        /// Captured runtime diagnostic output.
        stderr: String,
    },

    /// Corrupt or incompatible transactional WAL journal encountered during `ISAM` recovery or rollback.
    #[display("ISAM WAL journal error on `{path}` at frame {frame_index}: {reason}")]
    #[from(ignore)]
    IsamWalJournal {
        /// Journal file path or virtual storage label.
        path: String,
        /// Zero-based WAL undo frame index (`0` for the journal header).
        frame_index: u64,
        /// Human-readable failure description.
        reason: String,
    },

    /// Operating-system byte-range record lock acquisition or release failure (`fcntl` / `LockFileEx`).
    #[display("OS byte-range record lock failure on `{path}` at slot {offset:#x}: {reason}")]
    #[from(ignore)]
    OsRecordLock {
        /// Physical file path targeted by the record lock operation.
        path: String,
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
    #[display("terminfo entry `{term_name}` invalid at `{path}`: {reason}")]
    #[from(ignore)]
    TerminfoDatabase {
        /// `$TERM` terminal type identifier (e.g. `"xterm-256color"`).
        term_name: String,
        /// Probed binary terminfo file path.
        path: String,
        /// Detailed binary header or section validation failure reason.
        reason: String,
    },

    /// Embedded `EXEC SQL` or `EXEC CICS` preprocessing failure.
    #[display("embedded `{kind}` preprocessing failed at {location}: {reason}")]
    #[from(ignore)]
    ExecPreprocess {
        /// Strongly-typed embedded statement family (`Sql` or `Cics`).
        kind: ExecStatementKind,
        /// Formatted `file:line:column` source locus.
        location: String,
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

#[cfg(test)]
mod tests {
    //! Exhaustive formatting and `std::error::Error::source()` unit tests covering every variant of [`CoblangError`].

    use std::error::Error as _;

    use super::CoblangError;
    use crate::bounds::{FileStatusKind, ResourceLimitKind};
    use crate::domain::{
        BenchmarkRegressionMetric, BenchmarkToolRole, DebugInfoFormat, DecimalOpKind,
        ExecStatementKind, FeatureTag, HirConstructKind, LtoMode, LtoPipelineStage,
        MarkupFormatKind, MlirBuildConstruct, MlirVerifyStage, MsvcCrtLinkage,
        MsvcDiscoveryComponent, TextEncoding, WasmComponentStage, WitConstructKind,
    };
    use crate::span::{ColumnNumber, LineNumber};

    /// Verifies that `rendered` is non-empty without triggering `clippy::non_empty_string_check` / `assert!(!is_empty)`.
    ///
    /// # Arguments
    ///
    /// * `rendered` - Formatted diagnostic text to check.
    ///
    /// # Panics
    ///
    /// Panics if `rendered` is empty.
    fn check_non_empty(rendered: &str) {
        assert_ne!(rendered, "");
    }

    /// Returns the first batch of [`CoblangError`] variants (CLI, preprocessing, HIR, MLIR, and codegen).
    fn sample_frontend_and_codegen_errors() -> Vec<CoblangError> {
        let ln1 = LineNumber::ONE;
        let col1 = ColumnNumber::ONE;
        vec![
            CoblangError::InvalidCli {
                message: String::from("bad flag"),
            },
            CoblangError::ManifestFormat {
                line: ln1,
                message: String::from("bad manifest"),
            },
            CoblangError::InvalidRegex {
                pattern: String::from("["),
                reason: String::from("unclosed"),
            },
            CoblangError::ImportParse {
                source_file: String::from("run.at"),
                line: ln1,
                message: String::from("bad macro"),
            },
            CoblangError::RunnerExecution {
                test_id: String::from("canary/01"),
                message: String::from("spawn failed"),
            },
            CoblangError::RatchetViolation {
                summary: String::from("1 XFAIL"),
            },
            CoblangError::ConfigLoad {
                path: String::from("default.conf"),
                line: ln1,
                message: String::from("bad key"),
            },
            CoblangError::EncodingConversion {
                encoding: TextEncoding::Ascii,
                byte_offset: 0,
                message: String::from("non-ascii"),
            },
            CoblangError::PreprocessError {
                file: String::from("p.cob"),
                line: ln1,
                column: col1,
                message: String::from("missing copybook"),
            },
            CoblangError::SemanticError {
                diagnostic_count: 1,
                first_message: String::from("type mismatch"),
            },
            CoblangError::InvalidDomainValue {
                domain_type: "DigitCount",
                value: String::from("0"),
                reason: String::from("must be >= 1"),
            },
            CoblangError::HirLowering {
                construct: HirConstructKind::HirModule,
                location: String::from("p.cob:1:1"),
                message: String::from("empty module"),
            },
            CoblangError::MlirVerification {
                stage: MlirVerifyStage::BuiltinModule,
                ir_snippet: String::from("module {}"),
                message: String::from("invalid op"),
            },
            CoblangError::MlirPassExecution {
                pass_pipeline: String::from("cobol-to-llvm"),
                message: String::from("pass failed"),
            },
            CoblangError::MlirIrBuild {
                construct: MlirBuildConstruct::OperationBuilderBuild,
                message: String::from("null op"),
            },
            CoblangError::UnsupportedToolchain {
                requested: String::from("19"),
                reason: String::from("need 20 or 23"),
            },
            CoblangError::CodegenTarget {
                triple: String::from("bad-triple"),
                message: String::from("unknown target"),
            },
            CoblangError::LinkerInvocation {
                linker_bin: String::from("cc"),
                exit_code: Some(1),
                stderr: String::from("undef"),
            },
        ]
    }

    /// Returns the second batch of [`CoblangError`] variants (runtime, decimal, benchmarks, and toolchain).
    fn sample_runtime_and_benchmark_errors() -> Vec<CoblangError> {
        vec![
            CoblangError::DecimalDomain {
                operation: DecimalOpKind::Divide,
                message: String::from("div by zero"),
            },
            CoblangError::PictureCodec {
                picture: String::from("9(99)"),
                message: String::from("overflow"),
            },
            CoblangError::RuntimeFileIo {
                file_name: String::from("F"),
                status: FileStatusKind::FileNotFound35.code(),
                message: String::from("not found"),
            },
            CoblangError::IsamStorage {
                path: String::from("f.isam"),
                page_id: 0,
                message: String::from("crc"),
            },
            CoblangError::SortMerge {
                message: String::from("spill failed"),
            },
            CoblangError::ReportEngine {
                report_name: String::from("R"),
                message: String::from("not active"),
            },
            CoblangError::ScreenBackend {
                message: String::from("tty err"),
            },
            CoblangError::XmlJsonProcess {
                kind: MarkupFormatKind::Xml,
                offset: 2,
                message: String::from("bad tag"),
            },
            CoblangError::DynamicModuleLoad {
                module_name: String::from("M"),
                searched_paths: String::from("."),
                message: String::from("missing"),
            },
            CoblangError::AbiNullOrInvalidPointer {
                symbol: "cob_init",
                param_name: "argv",
            },
            CoblangError::UnimplementedFeature {
                feature: FeatureTag::FeatureOo,
                construct: String::from("INTERFACE-ID"),
                location: String::from("i.cob:1:1"),
            },
            CoblangError::ResourceLimitExceeded {
                resource: ResourceLimitKind::CopyDepth,
                limit: 64,
                observed: 65,
            },
            CoblangError::BenchmarkToolMissing {
                tool: BenchmarkToolRole::Hyperfine,
                reason: String::from("not on PATH"),
            },
            CoblangError::BenchmarkParityMismatch {
                workload: String::from("w1"),
                details: String::from("diff"),
            },
            CoblangError::BenchmarkJsonParse {
                context: String::from("out.json"),
                message: String::from("invalid json"),
            },
            CoblangError::BenchmarkMarkdownMarkers {
                path: String::from("BENCHMARKS.md"),
                message: String::from("no markers"),
            },
            CoblangError::LlvmPassBuilderFailure {
                pipeline: String::from("default<O2>"),
                triple: String::from("x86_64-unknown-linux-gnu"),
                message: String::from("pass err"),
            },
            CoblangError::BenchmarkRegressionExceeded {
                metric: BenchmarkRegressionMetric::WorkloadRatio,
                workload: String::from("w1"),
                observed_ratio: String::from("1.10x"),
                ceiling_ratio: String::from("1.00x"),
            },
        ]
    }

    /// Returns the third batch of [`CoblangError`] variants (MSVC, LTO, and WebAssembly).
    fn sample_platform_and_wasm_errors() -> Vec<CoblangError> {
        vec![
            CoblangError::MsvcToolchainDiscovery {
                component: MsvcDiscoveryComponent::Linker,
                reason: String::from("missing link.exe"),
            },
            CoblangError::CrtLinkageMismatch {
                expected_crt: MsvcCrtLinkage::DynamicMd,
                detected_crt: String::from("/MT"),
                library_path: String::from("mlir.lib"),
            },
            CoblangError::DebugInfoEmission {
                format: DebugInfoFormat::DwarfV4,
                target_triple: String::from("x86_64-unknown-linux-gnu"),
                message: String::from("bad scope"),
            },
            CoblangError::LtoPipeline {
                mode: LtoMode::Thin,
                stage: LtoPipelineStage::PreLinkPasses,
                message: String::from("lto err"),
            },
            CoblangError::BenchmarkReportSchema {
                path: String::from("r.json"),
                field: "workloads",
                message: String::from("missing"),
            },
            CoblangError::BenchmarkMatrixIncomplete {
                missing_platforms: String::from("linux-arm64"),
                provided_platforms: String::from("linux-x86_64"),
            },
            CoblangError::BenchmarkWorkloadSetMismatch {
                platform: String::from("macos-aarch64"),
                expected_stems: String::from("b1"),
                actual_stems: String::from("b2"),
            },
            CoblangError::WasmSysrootMissing {
                triple: String::from("wasm32-wasip1"),
                searched_paths: String::from("target/wasm-sysroot"),
                reason: String::from("missing archive"),
            },
            CoblangError::WasmBinaryValidation {
                path: String::from("a.wasm"),
                offset: 0,
                message: String::from("bad magic"),
            },
            CoblangError::WasmAbiSignatureMismatch {
                symbol: String::from("cob_move"),
                expected_sig: String::from("(i32, i32)"),
                found_sig: String::from("(i64, i32)"),
            },
            CoblangError::WasmOptimizerInvocation {
                tool_bin: String::from("wasm-opt"),
                exit_code: Some(1),
                stderr: String::from("opt err"),
            },
            CoblangError::WasmComponentPackaging {
                target: String::from("wasm32-wasip2"),
                stage: WasmComponentStage::ComponentNew,
                message: String::from("adapter err"),
            },
            CoblangError::WitGeneration {
                program_id: String::from("PROG"),
                construct: WitConstructKind::LinkageSection,
                reason: String::from("unsupported ptr"),
            },
            CoblangError::WasmRuntimeExecution {
                runtime_bin: String::from("wasmtime"),
                module_path: String::from("a.wasm"),
                exit_code: Some(1),
                stderr: String::from("trap"),
            },
            CoblangError::WasmShowcaseProtocol {
                endpoint: "passglass_compile_json",
                message: String::from("missing source field"),
            },
            CoblangError::HirDebuggerLimitExceeded {
                max_steps: 1_000_000,
                observed_steps: 1_000_001,
                last_line: LineNumber::ONE,
            },
            CoblangError::HirDebuggerInvalidSession {
                session_id: 42,
                reason: String::from("unknown session handle"),
            },
        ]
    }

    /// Returns the fourth batch of [`CoblangError`] variants (ISAM WAL, record lock, codepage, XML schema, terminfo, and `EXEC`).
    fn sample_storage_and_markup_errors() -> Vec<CoblangError> {
        let ln1 = LineNumber::ONE;
        vec![
            CoblangError::IsamWalJournal {
                path: String::from("f.wal"),
                frame_index: 1,
                reason: String::from("bad crc"),
            },
            CoblangError::OsRecordLock {
                path: String::from("f.dat"),
                offset: 0,
                reason: String::from("EACCES"),
            },
            CoblangError::CodepageConversion {
                codepage: String::from("IBM037"),
                byte_offset: 1,
                reason: String::from("unmapped"),
            },
            CoblangError::UnsupportedCodepage {
                requested: String::from("UNKNOWN"),
                supported_hint: "UTF-8, EBCDIC",
            },
            CoblangError::XmlSchemaValidation {
                schema_label: String::from("s.xsd"),
                line: ln1,
                reason: String::from("no root"),
            },
            CoblangError::TerminfoDatabase {
                term_name: String::from("vt100"),
                path: String::from("/etc/terminfo"),
                reason: String::from("short"),
            },
            CoblangError::ExecPreprocess {
                kind: ExecStatementKind::Cics,
                location: String::from("c.cob:1:1"),
                reason: String::from("empty"),
            },
        ]
    }

    /// Exercises `Display` on every variant of the error-classification enums (`LtoPipelineStage`..`MsvcDiscoveryComponent`).
    fn exercise_classification_enums_part_a() {
        for st in [
            LtoPipelineStage::PreLinkPasses,
            LtoPipelineStage::BitcodeWrite,
            LtoPipelineStage::LldLink,
        ] {
            check_non_empty(&st.to_string());
        }
        for mf in [MarkupFormatKind::Xml, MarkupFormatKind::Json] {
            check_non_empty(&mf.to_string());
        }
        for ek in [ExecStatementKind::Sql, ExecStatementKind::Cics] {
            check_non_empty(&ek.to_string());
        }
        for tr in [
            BenchmarkToolRole::Coblang,
            BenchmarkToolRole::Cobc,
            BenchmarkToolRole::Gcobol,
            BenchmarkToolRole::CobcOrGcobol,
            BenchmarkToolRole::Hyperfine,
            BenchmarkToolRole::Wasmtime,
            BenchmarkToolRole::WasmOpt,
        ] {
            check_non_empty(&tr.to_string());
        }
        for bm in [
            BenchmarkRegressionMetric::WorkloadRatio,
            BenchmarkRegressionMetric::GeomeanRatio,
            BenchmarkRegressionMetric::TotalRatio,
            BenchmarkRegressionMetric::O3VsO2,
            BenchmarkRegressionMetric::WasmO3JitVsO2,
            BenchmarkRegressionMetric::WasmO3AotVsO2,
            BenchmarkRegressionMetric::WasmOzBytes,
        ] {
            check_non_empty(&bm.to_string());
        }
        for mc in [
            MsvcDiscoveryComponent::Arch,
            MsvcDiscoveryComponent::VsWhere,
            MsvcDiscoveryComponent::VcTools,
            MsvcDiscoveryComponent::WindowsSdkUcrt,
            MsvcDiscoveryComponent::Linker,
            MsvcDiscoveryComponent::Cl,
        ] {
            check_non_empty(&mc.to_string());
        }
    }

    /// Exercises `Display` on every variant of the remaining error-classification enums (`WasmComponentStage`..`WitConstructKind`).
    fn exercise_classification_enums_part_b() {
        for ws in [
            WasmComponentStage::ToolLocate,
            WasmComponentStage::ToolSpawn,
            WasmComponentStage::AdapterLocate,
            WasmComponentStage::WitEmbed,
            WasmComponentStage::ComponentNew,
        ] {
            check_non_empty(&ws.to_string());
        }
        for mv in [
            MlirVerifyStage::BuiltinModule,
            MlirVerifyStage::DialectLookup,
            MlirVerifyStage::DialectOperation,
            MlirVerifyStage::StorageHexInit,
            MlirVerifyStage::OperationBuild,
            MlirVerifyStage::PassInvariant,
        ] {
            check_non_empty(&mv.to_string());
        }
        for hc in [
            HirConstructKind::HirModule,
            HirConstructKind::CompilationGroup,
            HirConstructKind::MoveCorresponding,
            HirConstructKind::ProgramUnit,
        ] {
            check_non_empty(&hc.to_string());
        }
        for mb in [
            MlirBuildConstruct::CfSwitch,
            MlirBuildConstruct::DenseElementsAttributeNew,
            MlirBuildConstruct::DenseI32ArrayAttributeElement,
            MlirBuildConstruct::DenseI32ArrayAttributeTryFrom,
            MlirBuildConstruct::IntegerAttributeTryFrom,
            MlirBuildConstruct::StringAttributeTryFrom,
            MlirBuildConstruct::BlockArgument,
            MlirBuildConstruct::OperationBuilderBuild,
            MlirBuildConstruct::OperationAttribute,
            MlirBuildConstruct::OperationOperand,
            MlirBuildConstruct::OperationRegion,
            MlirBuildConstruct::OperationResult,
            MlirBuildConstruct::AttributeParse,
            MlirBuildConstruct::ModuleParse,
            MlirBuildConstruct::TypeParse,
        ] {
            check_non_empty(&mb.to_string());
        }
        for dk in [
            DecimalOpKind::BinaryCodec,
            DecimalOpKind::PackedCodec,
            DecimalOpKind::ZonedCodec,
            DecimalOpKind::FloatBinaryCodec,
            DecimalOpKind::FloatDecimalCodec,
            DecimalOpKind::FixedDecimalConstruct,
            DecimalOpKind::FixedDecimalParse,
            DecimalOpKind::FixedDecimalRescale,
            DecimalOpKind::Divide,
            DecimalOpKind::Power,
            DecimalOpKind::WideIntParse,
            DecimalOpKind::MoveNumeric,
            DecimalOpKind::FormatDisplay,
            DecimalOpKind::EvalStack,
            DecimalOpKind::InitializeReplacing,
            DecimalOpKind::ConstantFold,
        ] {
            check_non_empty(&dk.to_string());
        }
        for wk in [
            WitConstructKind::Identifier,
            WitConstructKind::Module,
            WitConstructKind::Package,
            WitConstructKind::LinkageSection,
            WitConstructKind::ProcedureUsing,
            WitConstructKind::ProcedureReturning,
            WitConstructKind::FunctionReturning,
            WitConstructKind::GroupRecord,
        ] {
            check_non_empty(&wk.to_string());
        }
    }

    /// Instantiates every single variant of [`CoblangError`] and verifies non-empty `Display`, `Debug`, and `Error::source()`.
    ///
    /// # Panics
    ///
    /// Panics if any variant produces an empty `Display` or unexpected `Error::source()`.
    #[test]
    fn exhaustive_coblang_error_variants_display_and_source() {
        let io_variant = CoblangError::from(std::io::Error::other("io failure"));
        assert!(io_variant.to_string().contains("io failure"));
        assert!(io_variant.source().is_some());

        assert_eq!(LineNumber::from_one_based_clamped(0), LineNumber::ONE);
        assert_eq!(
            LineNumber::from_one_based_clamped(usize::MAX).get(),
            u32::MAX
        );
        assert_eq!(ColumnNumber::from_one_based_clamped(0), ColumnNumber::ONE);
        assert_eq!(
            ColumnNumber::from_one_based_clamped(usize::MAX).get(),
            u32::MAX
        );

        for batch in [
            sample_frontend_and_codegen_errors(),
            sample_runtime_and_benchmark_errors(),
            sample_platform_and_wasm_errors(),
            sample_storage_and_markup_errors(),
        ] {
            for variant in &batch {
                check_non_empty(&variant.to_string());
                check_non_empty(&format!("{variant:?}"));
                assert!(variant.source().is_none());
            }
        }
        exercise_classification_enums_part_a();
        exercise_classification_enums_part_b();
    }
}
