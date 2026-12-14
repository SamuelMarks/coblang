//! Unified error enumeration for all `coblang` compiler, runtime, runner, and importer crates.

#![deny(clippy::indexing_slicing)]

use derive_more::{Display, Error, From};

use crate::bounds::{FileStatusCode, ResourceLimitKind};
use crate::domain::{FeatureTag, TextEncoding};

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
        /// One-based line number in the manifest text where parsing failed.
        line: usize,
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
        /// One-based line number in the upstream file.
        line: usize,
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
        /// One-based line number inside `path`.
        line: usize,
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
        /// One-based line number.
        line: u32,
        /// One-based column number.
        column: u32,
        /// Preprocessor error description.
        message: String,
    },

    /// Lexical analysis error (invalid literal, malformed hex/national token, or invalid `PICTURE`).
    #[display("{file}:{line}:{column}: error: {message}")]
    #[from(ignore)]
    LexError {
        /// Source file path.
        file: String,
        /// One-based line number.
        line: u32,
        /// One-based column number.
        column: u32,
        /// Lexer error description.
        message: String,
    },

    /// Syntactic division, clause, or statement parse error.
    #[display("{file}:{line}:{column}: error: expected {expected}, found {found}")]
    #[from(ignore)]
    ParseError {
        /// Source file path.
        file: String,
        /// One-based line number.
        line: u32,
        /// One-based column number.
        column: u32,
        /// Expected grammar construct description.
        expected: String,
        /// Encountered token description.
        found: String,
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
        /// Syntactic construct name being lowered.
        construct: &'static str,
        /// Formatted `file:line:col` location.
        location: String,
        /// Detailed lowering failure explanation.
        message: String,
    },

    /// Custom `cobol` or `llvm` MLIR module verification failure.
    #[display("MLIR verification failed in stage `{stage}`: {message} ({ir_snippet})")]
    #[from(ignore)]
    MlirVerification {
        /// Pipeline stage where verification ran.
        stage: &'static str,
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
        /// Specific MLIR construct (`Module::parse`, `OperationBuilder`, `Attribute`, etc.).
        construct: &'static str,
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
        /// Arithmetic or codec operation name.
        operation: &'static str,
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
        /// `"XML"` or `"JSON"`.
        kind: &'static str,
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
        /// Binary or compiler role name (`"coblang"`, `"cobc"`, `"gcobol"`, or `"hyperfine"`).
        tool: String,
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
        /// Checked metric category (`"workload-ratio"`, `"total-ratio"`, or `"o3-vs-o2"`).
        metric: &'static str,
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
        /// Toolchain component being probed (`"vswhere"`, `"vc-tools"`, `"windows-sdk-ucrt"`, `"linker"`, `"cl"`).
        component: &'static str,
        /// Detailed human-readable discovery failure reason.
        reason: String,
    },

    /// Host C/C++ runtime library linkage mismatch (`/MD` vs `/MT`) between Cargo and LLVM/MLIR archives.
    #[display(
        "CRT linkage mismatch in `{library_path}`: expected `{expected_crt}`, detected `{detected_crt}`"
    )]
    #[from(ignore)]
    CrtLinkageMismatch {
        /// Expected MSVC runtime flag (`"/MD"` or `"/MT"`).
        expected_crt: &'static str,
        /// Detected LLVM/MLIR runtime setting.
        detected_crt: String,
        /// Probed library directory or archive path.
        library_path: String,
    },

    /// DWARF v4 or `CodeView`/PDB debug metadata synthesis or verification failure.
    #[display("{format} debug info emission failed for `{target_triple}`: {message}")]
    #[from(ignore)]
    DebugInfoEmission {
        /// Debug format label (`"DWARF-v4"` or `"CodeView-PDB"`).
        format: &'static str,
        /// Active target triple string.
        target_triple: String,
        /// Underlying LLVM verifier or builder diagnostic.
        message: String,
    },

    /// LLVM bitcode serialization or cross-language `ThinLTO`/`FatLTO` pipeline failure.
    #[display("{mode} LTO failure in stage `{stage}`: {message}")]
    #[from(ignore)]
    LtoPipeline {
        /// LTO flavor (`"ThinLTO"` or `"FatLTO"`).
        mode: &'static str,
        /// Pipeline stage (`"pre-link-passes"`, `"bitcode-write"`, or `"lld-link"`).
        stage: &'static str,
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
        /// Component pipeline stage (`"wit-embed"`, `"adapter-locate"`, or `"component-new"`).
        stage: &'static str,
        /// Detailed failure explanation.
        message: String,
    },

    /// WebAssembly Interface Types (`.wit`) synthesis failure for a COBOL compilation unit.
    #[display("WIT interface generation error in `{program_id}` ({construct}): {reason}")]
    #[from(ignore)]
    WitGeneration {
        /// COBOL `PROGRAM-ID` or `FUNCTION-ID` being exported to WIT.
        program_id: String,
        /// Specific COBOL construct (`"LINKAGE SECTION"`, `"PROCEDURE USING"`, etc.).
        construct: &'static str,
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
        /// One-based XML/XSD line number (`0` when line tracking is unavailable).
        line: u32,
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
        /// Embedded statement family (`"EXEC SQL"` or `"EXEC CICS"`).
        kind: &'static str,
        /// Formatted `file:line:column` source locus.
        location: String,
        /// Detailed diagnostic or external precompiler failure message.
        reason: String,
    },
}
