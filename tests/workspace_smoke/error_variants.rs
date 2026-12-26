//! Exhaustive `CoblangError` variant formatting and domain enum round-trip tests.

use std::error::Error as StdError;
use std::path::PathBuf;

use coblang_common::{
    Capability, CoblangError, ColumnNumber, CompilationMode, DebugInfoFormat, DiagnosticSeverity,
    Dialect, FeatureTag, FileStatusKind, LineNumber, LtoMode, MsvcCrtLinkage, NistModule,
    OptimizationLevel, ProcessExitStatus, Result, SourceFormat, SourceLocus, SuiteId, TargetTriple,
    TestOutcome, TextEncoding, WasmTargetTripleKind,
};

/// Exercises harness/frontend `Display` and `Error` implementations of [`CoblangError`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn all_error_variants_format_cleanly() -> Result<()> {
    let io_err: CoblangError = std::io::Error::other("disk full").into();
    assert!(io_err.to_string().contains("disk full"));
    assert!(io_err.source().is_some());
    assert_ne!(format!("{io_err:?}"), "");

    let frontend_errors = [
        CoblangError::InvalidCli {
            message: String::from("bad flag"),
        },
        CoblangError::ManifestFormat {
            line: LineNumber::from_one_based_clamped(7),
            message: String::from("bad col"),
        },
        CoblangError::InvalidRegex {
            pattern: String::from("["),
            reason: String::from("unclosed"),
        },
        CoblangError::ImportParse {
            source_file: PathBuf::from("a.cob"),
            line: LineNumber::from_one_based_clamped(3),
            message: String::from("oops"),
        },
        CoblangError::RunnerExecution {
            test_id: String::from("t1"),
            message: String::from("boom"),
        },
        CoblangError::RatchetViolation {
            summary: String::from("1 regression"),
        },
        CoblangError::ConfigLoad {
            path: PathBuf::from("default.conf"),
            line: LineNumber::from_one_based_clamped(12),
            message: String::from("unknown key"),
        },
        CoblangError::EncodingConversion {
            encoding: TextEncoding::Ebcdic,
            byte_offset: 4,
            message: String::from("invalid byte"),
        },
        CoblangError::PreprocessError {
            file: PathBuf::from("p.cob"),
            line: LineNumber::ONE,
            column: ColumnNumber::from_one_based_u32_clamped(7),
            message: String::from("bad continuation"),
        },
        CoblangError::SemanticError {
            diagnostic_count: 2,
            first_message: String::from("undefined identifier X"),
        },
        CoblangError::InvalidDomainValue {
            domain_type: "LevelNumber",
            value: String::from("50"),
            reason: String::from("out of range"),
        },
        CoblangError::HirLowering {
            construct: coblang_common::HirConstructKind::MoveCorresponding,
            location: SourceLocus::new(
                "p.cob",
                LineNumber::from_one_based_u32_clamped(10),
                ColumnNumber::from_one_based_u32_clamped(12),
            ),
            message: String::from("not a group"),
        },
    ];
    for err in &frontend_errors {
        assert_ne!(err.to_string(), "");
        assert!(err.source().is_none());
    }

    assert_eq!(coblang_test_runner::runner_smoke_check()?, 78);
    assert_eq!(coblang_test_importer::importer_smoke_check("abc")?, 3);
    assert!(coblang_test_importer::importer_smoke_check("").is_err());
    Ok(())
}

/// Exercises MLIR, codegen, and runtime `Display`/`Error` variants of [`CoblangError`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn backend_and_runtime_error_variants_format_cleanly() -> Result<()> {
    let backend_errors = [
        CoblangError::MlirVerification {
            stage: coblang_common::MlirVerifyStage::DialectLookup,
            ir_snippet: String::from("cobol.move"),
            message: String::from("missing operand"),
        },
        CoblangError::MlirPassExecution {
            pass_pipeline: String::from("lower-to-llvm"),
            message: String::from("pass failed"),
        },
        CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::OperationBuilderBuild,
            message: String::from("invalid operand count"),
        },
        CoblangError::UnsupportedToolchain {
            requested: String::from("19"),
            reason: String::from("expected 20 or 23"),
        },
        CoblangError::CodegenTarget {
            triple: TargetTriple::from("unknown-triple"),
            message: String::from("no target"),
        },
        CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from("clang"),
            exit_code: ProcessExitStatus::Code(1),
            stderr: String::from("undefined symbol"),
        },
        CoblangError::DecimalDomain {
            operation: coblang_common::DecimalOpKind::Divide,
            message: String::from("division by zero"),
        },
        CoblangError::PictureCodec {
            picture: String::from("9(40)"),
            message: String::from("too wide"),
        },
        CoblangError::RuntimeFileIo {
            file_name: String::from("INFILE"),
            status: FileStatusKind::FileNotFound35.code(),
            message: String::from("missing file"),
        },
        CoblangError::IsamStorage {
            path: PathBuf::from("idx.dat"),
            page_id: 3,
            message: String::from("bad crc"),
        },
        CoblangError::SortMerge {
            message: String::from("nested sort active"),
        },
        CoblangError::ReportEngine {
            report_name: String::from("RPT1"),
            message: String::from("not initiated"),
        },
        CoblangError::ScreenBackend {
            message: String::from("pty closed"),
        },
        CoblangError::XmlJsonProcess {
            kind: coblang_common::MarkupFormatKind::Xml,
            offset: 9,
            message: String::from("unclosed tag"),
        },
        CoblangError::DynamicModuleLoad {
            module_name: String::from("SUBPROG"),
            searched_paths: String::from("."),
            message: String::from("not found"),
        },
        CoblangError::AbiNullOrInvalidPointer {
            symbol: "cob_move",
            param_name: "src",
        },
        CoblangError::UnimplementedFeature {
            feature: FeatureTag::FeatureOo,
            construct: String::from("CLASS-ID"),
            location: SourceLocus::new(
                "oo.cob",
                LineNumber::ONE,
                ColumnNumber::from_one_based_u32_clamped(8),
            ),
        },
    ];
    for err in &backend_errors {
        assert_ne!(err.to_string(), "");
        assert_ne!(format!("{err:?}"), "");
        assert!(err.source().is_none());
    }
    core::hint::black_box(Ok(()))
}

/// Exercises benchmark and LLVM `PassBuilder` `Display`/`Error` variants of [`CoblangError`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn benchmark_and_passbuilder_error_variants_format_cleanly() -> Result<()> {
    let bench_errors = [
        CoblangError::BenchmarkToolMissing {
            tool: coblang_common::BenchmarkToolRole::Gcobol,
            reason: String::from("binary not found on PATH"),
        },
        CoblangError::BenchmarkParityMismatch {
            workload: String::from("bench_01"),
            details: String::from("stdout mismatch"),
        },
        CoblangError::BenchmarkJsonParse {
            context: String::from("run.json"),
            message: String::from("missing results array"),
        },
        CoblangError::BenchmarkMarkdownMarkers {
            path: PathBuf::from("BENCHMARKS.md"),
            message: String::from("missing start marker"),
        },
        CoblangError::LlvmPassBuilderFailure {
            pipeline: String::from("default<O2>"),
            triple: TargetTriple::from("aarch64-apple-darwin"),
            message: String::from("unknown pass"),
        },
        CoblangError::BenchmarkRegressionExceeded {
            metric: coblang_common::BenchmarkRegressionMetric::WorkloadRatio,
            workload: String::from("06_table_search_subscript"),
            observed_ratio: String::from("1.25x"),
            ceiling_ratio: String::from("1.00x"),
        },
        CoblangError::MsvcToolchainDiscovery {
            component: coblang_common::MsvcDiscoveryComponent::VsWhere,
            reason: String::from("Visual Studio Build Tools not found"),
        },
        CoblangError::CrtLinkageMismatch {
            expected_crt: MsvcCrtLinkage::DynamicMd,
            detected_crt: String::from("/MT"),
            library_path: PathBuf::from("C:\\llvm-mlir-20\\lib"),
        },
        CoblangError::DebugInfoEmission {
            format: DebugInfoFormat::CodeViewPdb,
            target_triple: TargetTriple::from("x86_64-pc-windows-msvc"),
            message: String::from("invalid subprogram scope"),
        },
        CoblangError::LtoPipeline {
            mode: LtoMode::Thin,
            stage: coblang_common::LtoPipelineStage::BitcodeWrite,
            message: String::from("summary index failure"),
        },
        CoblangError::BenchmarkReportSchema {
            path: PathBuf::from("bench-linux-x86_64.json"),
            field: "workloads",
            message: String::from("expected array"),
        },
        CoblangError::BenchmarkMatrixIncomplete {
            missing_platforms: String::from("windows-arm64"),
            provided_platforms: String::from("macos-aarch64, linux-x86_64"),
        },
        CoblangError::BenchmarkWorkloadSetMismatch {
            platform: String::from("windows-x86_64"),
            expected_stems: String::from("bench_01, bench_02"),
            actual_stems: String::from("bench_01"),
        },
    ];
    for err in &bench_errors {
        assert_ne!(err.to_string(), "");
        assert_ne!(format!("{err:?}"), "");
        assert!(err.source().is_none());
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `Display` and `Error` formatting on all WebAssembly `CoblangError` variants.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_error_variants_format_cleanly() -> Result<()> {
    let wasm_errors = [
        CoblangError::WasmSysrootMissing {
            triple: WasmTargetTripleKind::Wasm32Wasip1,
            searched_paths: String::from("/opt/coblang/lib/coblang/wasm32-wasip1"),
            reason: String::from("libcoblang_rt.a not found"),
        },
        CoblangError::WasmBinaryValidation {
            path: PathBuf::from("app.wasm"),
            offset: 4,
            message: String::from("invalid WASM version word"),
        },
        CoblangError::WasmAbiSignatureMismatch {
            symbol: String::from("coblang_rt_alloc_fill_pattern"),
            expected_sig: String::from("(i64, ptr, i64, i32) -> ptr"),
            found_sig: String::from("(i64, ptr, i32, i32) -> ptr"),
        },
        CoblangError::WasmOptimizerInvocation {
            tool_bin: PathBuf::from("wasm-opt"),
            exit_code: ProcessExitStatus::Code(1),
            stderr: String::from("unexpected opcode"),
        },
        CoblangError::WasmComponentPackaging {
            target: String::from("wasm32-wasip2"),
            stage: coblang_common::WasmComponentStage::ComponentNew,
            message: String::from("missing preview1 adapter"),
        },
        CoblangError::WitGeneration {
            program_id: String::from("CALC-TAX"),
            construct: coblang_common::WitConstructKind::LinkageSection,
            reason: String::from("unmapped pointer parameter"),
        },
        CoblangError::WasmRuntimeExecution {
            runtime_bin: PathBuf::from("wasmtime"),
            module_path: PathBuf::from("app.wasm"),
            exit_code: ProcessExitStatus::Code(134),
            stderr: String::from("wasm trap: unreachable"),
        },
    ];
    for err in &wasm_errors {
        assert_ne!(err.to_string(), "");
        assert_ne!(format!("{err:?}"), "");
        assert!(err.source().is_none());
    }
    core::hint::black_box(Ok(()))
}

/// Exercises round-trip parsing and invalid-token branches for compiler domain enums.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn compiler_domain_enum_roundtrips() -> Result<()> {
    for m in [
        CompilationMode::PreprocessOnly,
        CompilationMode::SyntaxOnly,
        CompilationMode::EmitAssembly,
        CompilationMode::EmitLlvmIr,
        CompilationMode::CompileObject,
        CompilationMode::CompileModule,
        CompilationMode::BuildExecutable,
    ] {
        assert_eq!(CompilationMode::parse_token(m.as_str(), 1)?, m);
    }
    assert!(CompilationMode::parse_token("nope", 1).is_err());

    for f in [SourceFormat::Auto, SourceFormat::Fixed, SourceFormat::Free] {
        assert_eq!(SourceFormat::parse_token(f.as_str(), 1)?, f);
    }
    assert!(SourceFormat::parse_token("weird", 1).is_err());

    assert_eq!(Dialect::ALL.len(), 17);
    for &d in Dialect::ALL {
        assert_eq!(Dialect::from_cli_name(d.as_str())?, d);
        assert_ne!(d.display_label(), "");
        if d.is_pre_cobol85() {
            assert!(d.is_cobol85_or_earlier());
            assert!(d.is_standard_cobol());
        }
        if d.is_cobol85_or_earlier() {
            assert!(d.is_standard_cobol());
        }
    }
    assert!(Dialect::Cobol60.is_pre_cobol85());
    assert!(!Dialect::Cobol85.is_pre_cobol85());
    assert!(Dialect::Cobol85.is_cobol85_or_earlier());
    assert!(!Dialect::Cobol2002.is_cobol85_or_earlier());
    assert!(Dialect::Cobol2023.is_standard_cobol());
    assert!(!Dialect::Gnu.is_standard_cobol());
    for alias in [
        "cobol-60",
        "cobol-61",
        "cobol-61-ext",
        "cobol61-extended",
        "cobol-61-extended",
        "cobol-65",
        "cobol-68",
        "cobol-74",
        "cobol-85",
        "cobol-2002",
        "cobol-2014",
        "cobol-2023",
        "iso",
        "ibm-strict",
        "mvs",
        "mvs-strict",
        "mf-strict",
        "cobol-gnu",
        "bs2000-strict",
        "acu-strict",
        "rm",
        "rm-strict",
    ] {
        assert!(Dialect::from_cli_name(alias).is_ok());
    }
    assert!(Dialect::from_cli_name("unknown-dialect").is_err());

    for o in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
        OptimizationLevel::Os,
        OptimizationLevel::Oz,
    ] {
        assert_eq!(OptimizationLevel::parse_flag(o.as_flag(), 1)?, o);
    }
    assert_eq!(
        OptimizationLevel::parse_flag("-O", 1)?,
        OptimizationLevel::O1
    );
    assert_eq!(
        OptimizationLevel::parse_flag("-Ofast", 1)?,
        OptimizationLevel::O3
    );
    assert_eq!(
        OptimizationLevel::parse_flag("-Oz", 1)?,
        OptimizationLevel::Oz
    );
    assert!(OptimizationLevel::parse_flag("-O99", 1).is_err());

    for enc in [
        TextEncoding::Ascii,
        TextEncoding::Ebcdic,
        TextEncoding::Codepage(String::from("CP1140")),
    ] {
        assert_eq!(TextEncoding::parse_token(&enc.to_token(), 1)?, enc);
    }
    assert!(TextEncoding::parse_token("codepage:", 1).is_err());
    assert!(TextEncoding::parse_token("utf32", 1).is_err());
    Ok(())
}

/// Exercises round-trip parsing and invalid-token branches for harness taxonomy enums.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn harness_taxonomy_enum_roundtrips() -> Result<()> {
    for s in [
        SuiteId::Canary,
        SuiteId::Gcobol,
        SuiteId::GnuCobol,
        SuiteId::Nist85,
    ] {
        assert_eq!(SuiteId::parse_token(s.as_str(), 1)?, s);
    }
    assert!(SuiteId::parse_token("other", 1).is_err());

    for sev in [
        DiagnosticSeverity::Error,
        DiagnosticSeverity::Warning,
        DiagnosticSeverity::Note,
    ] {
        assert_eq!(DiagnosticSeverity::parse_token(sev.as_str(), 1)?, sev);
    }
    assert!(DiagnosticSeverity::parse_token("fatal", 1).is_err());

    for out in [
        TestOutcome::Pass,
        TestOutcome::Fail,
        TestOutcome::XFail,
        TestOutcome::XPass,
        TestOutcome::Skip,
    ] {
        assert_eq!(TestOutcome::parse_token(out.as_str(), 1)?, out);
    }
    assert!(TestOutcome::parse_token("FLAKY", 1).is_err());

    for cap in [
        Capability::SharedLibraries,
        Capability::CCompiler,
        Capability::PosixTools,
        Capability::BigEndian,
        Capability::LittleEndian,
        Capability::Int128,
        Capability::Isam,
        Capability::Xml,
        Capability::Json,
        Capability::CursesPty,
        Capability::IconvCodepage(String::from("IBM1140")),
    ] {
        assert_eq!(Capability::parse_token(&cap.to_token(), 1)?, cap);
    }
    assert!(Capability::parse_token("iconv:", 1).is_err());
    assert!(Capability::parse_token("quantum", 1).is_err());

    for tag in FeatureTag::ALL {
        assert_eq!(FeatureTag::parse_token(tag.as_str(), 1)?, *tag);
    }
    assert!(FeatureTag::parse_token("feature:nonexistent", 1).is_err());

    for m in NistModule::ALL {
        assert_eq!(NistModule::from_code(m.code(), 1)?, *m);
    }
    assert!(NistModule::from_code("ZZ", 1).is_err());
    Ok(())
}
