//! Comprehensive tests for `coblang-common` error types, domain enums, and manifest bundle codec.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::error::Error as StdError;

use coblang_common::{
    ByteLength, ByteOffset, CCompilerFlavor, Capability, CleanPagePoolCapacity, CoblangError,
    CobolExitCode, CodepageId, ColumnNumber, CompilationMode, CompileCSpec, CompileCobolSpec,
    DataItemId, DebugInfoFormat, DecimalOutlineDigitThreshold, DiagnosticSeverity, Dialect,
    DigitCount, ExpansionId, ExpectedDiagnostic, FeatureTag, FileConnectorId, FileId,
    FileLockBatchHint, FileStatusCode, FileStatusKind, IoSlabCapacity, LevelNumber, LineNumber,
    LinkerFlavor, LlvmPassPipelinePreset, LlvmToolchainVersion, LtoMode, MsvcCrtLinkage,
    NistModule, OptimizationLevel, OutputMatcher, PackedByteLen, PointerByteWidth, ProcedureId,
    ProgramUnitId, Provenance, RecordLockSlotOffset, ReportId, ResolvedLocation, ResourceLimitKind,
    Result, RunBinarySpec, RuntimeLinkStrategy, SanitizerKind, SanitizerSet, ScaleFactor, ScopeId,
    SourceFormat, SourceSpan, SpeedupRatioCeiling, StackReserveBytes, StandardEra,
    StorageLinkageScope, SuiteId, SymbolId, TargetArch, TargetCpuSpec, TargetDataModel,
    TargetEndianness, TargetObjectFormat, TargetOsFamily, TestManifest, TestOutcome, TestStep,
    TextEncoding, WalGeneration, WasmExecutionModel, WasmFeatureProfile, WasmFeatureSet,
    WasmMemoryPages, WasmOptMode, WasmSubtargetFeature, WasmTargetTripleKind, WorkspaceFile,
    decode_manifest_bundle, encode_manifest_bundle, hex_decode, hex_decode_utf8, hex_encode,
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
            source_file: String::from("a.cob"),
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
            path: String::from("default.conf"),
            line: LineNumber::from_one_based_clamped(12),
            message: String::from("unknown key"),
        },
        CoblangError::EncodingConversion {
            encoding: TextEncoding::Ebcdic,
            byte_offset: 4,
            message: String::from("invalid byte"),
        },
        CoblangError::PreprocessError {
            file: String::from("p.cob"),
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
            location: String::from("p.cob:10:12"),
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
#[test]
fn backend_and_runtime_error_variants_format_cleanly() {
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
            triple: String::from("unknown-triple"),
            message: String::from("no target"),
        },
        CoblangError::LinkerInvocation {
            linker_bin: String::from("clang"),
            exit_code: Some(1),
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
            path: String::from("idx.dat"),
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
            location: String::from("oo.cob:1:8"),
        },
    ];
    for err in &backend_errors {
        assert_ne!(err.to_string(), "");
        assert_ne!(format!("{err:?}"), "");
        assert!(err.source().is_none());
    }
}

/// Exercises benchmark and LLVM `PassBuilder` `Display`/`Error` variants of [`CoblangError`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn benchmark_and_passbuilder_error_variants_format_cleanly() {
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
            path: String::from("BENCHMARKS.md"),
            message: String::from("missing start marker"),
        },
        CoblangError::LlvmPassBuilderFailure {
            pipeline: String::from("default<O2>"),
            triple: String::from("aarch64-apple-darwin"),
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
            library_path: String::from("C:\\llvm-mlir-20\\lib"),
        },
        CoblangError::DebugInfoEmission {
            format: DebugInfoFormat::CodeViewPdb,
            target_triple: String::from("x86_64-pc-windows-msvc"),
            message: String::from("invalid subprogram scope"),
        },
        CoblangError::LtoPipeline {
            mode: LtoMode::Thin,
            stage: coblang_common::LtoPipelineStage::BitcodeWrite,
            message: String::from("summary index failure"),
        },
        CoblangError::BenchmarkReportSchema {
            path: String::from("bench-linux-x86_64.json"),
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
}

/// Exercises `Display` and `Error` formatting on all WebAssembly `CoblangError` variants.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_error_variants_format_cleanly() {
    let wasm_errors = [
        CoblangError::WasmSysrootMissing {
            triple: String::from("wasm32-wasip1"),
            searched_paths: String::from("/opt/coblang/lib/coblang/wasm32-wasip1"),
            reason: String::from("libcoblang_rt.a not found"),
        },
        CoblangError::WasmBinaryValidation {
            path: String::from("app.wasm"),
            offset: 4,
            message: String::from("invalid WASM version word"),
        },
        CoblangError::WasmAbiSignatureMismatch {
            symbol: String::from("coblang_rt_alloc_fill_pattern"),
            expected_sig: String::from("(i64, ptr, i64, i32) -> ptr"),
            found_sig: String::from("(i64, ptr, i32, i32) -> ptr"),
        },
        CoblangError::WasmOptimizerInvocation {
            tool_bin: String::from("wasm-opt"),
            exit_code: Some(1),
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
            runtime_bin: String::from("wasmtime"),
            module_path: String::from("app.wasm"),
            exit_code: Some(134),
            stderr: String::from("wasm trap: unreachable"),
        },
    ];
    for err in &wasm_errors {
        assert_ne!(err.to_string(), "");
        assert_ne!(format!("{err:?}"), "");
        assert!(err.source().is_none());
    }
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

/// Exercises full manifest bundle round-trip serialization.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn manifest_bundle_roundtrip() -> Result<()> {
    assert_eq!(hex_encode(b""), ".");
    assert_eq!(hex_decode(".", 1)?, Vec::<u8>::new());
    assert_eq!(hex_decode("414a4f", 1)?, b"AJO");
    assert_eq!(hex_decode("414A4F", 1)?, b"AJO");
    assert!(hex_decode("abc", 1).is_err());
    assert!(hex_decode("zz", 1).is_err());
    assert!(hex_decode("0z", 1).is_err());
    assert!(hex_decode_utf8("ff", 1).is_err());

    for om in [
        OutputMatcher::Ignore,
        OutputMatcher::Exact(String::from("hello\u{000a}")),
        OutputMatcher::Regex(String::from("^ok$")),
        OutputMatcher::NormalizedLines(String::from("line1")),
        OutputMatcher::Ccvs85Report {
            expected_pass: 12,
            expected_deleted: 1,
            expected_inspect: 2,
        },
    ] {
        let (k, p) = om.to_parts();
        assert_eq!(OutputMatcher::from_parts(k, &p, 1)?, om);
    }
    for (k, p) in [
        ("ccvs85", "1,2"),
        ("ccvs85", "x,1,2"),
        ("ccvs85", "1,x,2"),
        ("ccvs85", "1,2,x"),
        ("exact", "zz"),
        ("regex", "zz"),
        ("norm", "zz"),
        ("bogus", ""),
    ] {
        assert!(OutputMatcher::from_parts(k, p, 1).is_err());
    }

    let rich = sample_rich_manifest();
    let minimal = sample_minimal_manifest();
    let encoded = encode_manifest_bundle(&[rich.clone(), minimal.clone()]);
    let with_blank_line = format!("{encoded}\u{000a}");
    let decoded = decode_manifest_bundle(&with_blank_line)?;
    assert_eq!(decoded, vec![rich, minimal]);
    Ok(())
}

/// Builds a feature-rich [`TestManifest`] exercising every optional field and step variant.
fn sample_rich_manifest() -> TestManifest {
    TestManifest {
        id: String::from("gcobol/group1/check_88"),
        suite: SuiteId::Gcobol,
        provenance: Provenance {
            upstream_repo: String::from("https://github.com/gcc-mirror/gcc"),
            upstream_commit: String::from("6e0de8bd5ebb9a2b9903cb7348ae015d9ec7d765"),
            source_file: String::from("gcc/testsuite/cobol.dg/group1/check_88.cob"),
            source_line: 1,
            original_test_name: String::from("check_88"),
            spdx_license: String::from("GPL-3.0-or-later"),
        },
        files: vec![WorkspaceFile {
            relative_path: String::from("check_88.cob"),
            contents: b"IDENTIFICATION DIVISION.".to_vec(),
        }],
        steps: vec![
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from("input.dat"),
                contents: b"42".to_vec(),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("helper.c")],
                shared: false,
                output: String::from("helper.o"),
            }),
            TestStep::CompileCobol(CompileCobolSpec {
                mode: CompilationMode::BuildExecutable,
                format: SourceFormat::Free,
                dialect: Dialect::Cobol2023,
                optimization: OptimizationLevel::O2,
                encoding: TextEncoding::Ascii,
                sources: vec![String::from("check_88.cob"), String::from("helper.o")],
                include_dirs: vec![String::from("inc")],
                copy_exts: vec![String::from(".cpy")],
                library_dirs: vec![String::from("lib")],
                libraries: vec![String::from("m")],
                raw_flags: vec![String::from("-Wall")],
                output: String::from("a.out"),
                expected_success: true,
                expected_diagnostics: vec![
                    ExpectedDiagnostic {
                        file: String::from("check_88.cob"),
                        line: Some(4),
                        severity: DiagnosticSeverity::Warning,
                        message_pattern: String::from("warn"),
                    },
                    ExpectedDiagnostic {
                        file: String::new(),
                        line: None,
                        severity: DiagnosticSeverity::Note,
                        message_pattern: String::from("note"),
                    },
                ],
                bogus_patterns: vec![String::from("bogus")],
                allow_excess_errors: false,
                prune_patterns: vec![String::from("failed compiling")],
                env: vec![(String::from("COB_CONFIG_DIR"), String::from("/tmp"))],
            }),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./a.out"),
                via_cobcrun: false,
                args: vec![String::from("--arg1")],
                stdin: b"hello".to_vec(),
                env: vec![(String::from("DD_OUT"), String::from("out.txt"))],
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("OK")),
                stderr: OutputMatcher::Ignore,
                expected_files: vec![(
                    String::from("out.txt"),
                    OutputMatcher::NormalizedLines(String::from("DONE")),
                )],
                timeout_ms: 5000,
            }),
        ],
        torture_optimizations: vec![OptimizationLevel::O0, OptimizationLevel::O2],
        required_capabilities: vec![Capability::CCompiler],
        xfail_reason: Some(String::from("scaffold")),
        skip_reason: Some(String::from("manual")),
        feature_tags: vec![FeatureTag::FeatureLevel88],
        equivalent_tests: vec![String::from("gnucobol/run_fundamental/0001")],
    }
}

/// Builds a minimal [`TestManifest`] exercising empty lists and `None` fields.
fn sample_minimal_manifest() -> TestManifest {
    TestManifest {
        id: String::from("canary/minimal"),
        suite: SuiteId::Canary,
        provenance: Provenance {
            upstream_repo: String::from("local"),
            upstream_commit: String::from("HEAD"),
            source_file: String::from("minimal.cob"),
            source_line: 1,
            original_test_name: String::from("minimal"),
            spdx_license: String::from("Apache-2.0 WITH LLVM-exception"),
        },
        files: Vec::new(),
        steps: vec![
            TestStep::CompileCobol(CompileCobolSpec {
                mode: CompilationMode::SyntaxOnly,
                format: SourceFormat::Fixed,
                dialect: Dialect::Default,
                optimization: OptimizationLevel::O0,
                encoding: TextEncoding::Ebcdic,
                sources: Vec::new(),
                include_dirs: Vec::new(),
                copy_exts: Vec::new(),
                library_dirs: Vec::new(),
                libraries: Vec::new(),
                raw_flags: Vec::new(),
                output: String::new(),
                expected_success: false,
                expected_diagnostics: Vec::new(),
                bogus_patterns: Vec::new(),
                allow_excess_errors: true,
                prune_patterns: Vec::new(),
                env: Vec::new(),
            }),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("PROG"),
                via_cobcrun: true,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 1,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 1000,
            }),
        ],
        torture_optimizations: Vec::new(),
        required_capabilities: Vec::new(),
        xfail_reason: None,
        skip_reason: None,
        feature_tags: Vec::new(),
        equivalent_tests: Vec::new(),
    }
}

/// Exercises every malformed-input branch in [`decode_manifest_bundle`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn manifest_decoder_rejects_malformed_records() {
    let hdr = "COBLANG_MANIFEST_BUNDLE_V1";
    let base_cobol = "STEP_COBOL\u{0009}preprocess\u{0009}auto\u{0009}default\u{0009}-O0\u{0009}6173636969\u{0009}-\u{0009}-\u{0009}-\u{0009}-\u{0009}-\u{0009}-\u{0009}.\u{0009}1\u{0009}-\u{0009}-\u{0009}0\u{0009}-";
    let base_run = "STEP_RUN\u{0009}61\u{0009}0\u{0009}-\u{0009}.\u{0009}-\u{0009}0\u{0009}ignore\u{0009}\u{0009}ignore\u{0009}\u{0009}10";

    for structural in [
        String::new(),
        String::from("WRONG_HEADER"),
        format!("{hdr}\u{000a}END_TEST"),
        format!("{hdr}\u{000a}SUITE\u{0009}canary"),
        format!("{hdr}\u{000a}TEST\u{0009}61\u{000a}TEST\u{0009}62\u{000a}END_TEST"),
        format!("{hdr}\u{000a}TEST\u{0009}61"),
        format!("{hdr}\u{000a}TEST"),
        format!("{hdr}\u{000a}TEST\u{0009}zz\u{000a}END_TEST"),
    ] {
        assert!(decode_manifest_bundle(&structural).is_err());
    }

    let body_errors = [
        String::from("SUITE\u{0009}bad"),
        String::from("SUITE"),
        String::from("PROV\u{0009}61"),
        String::from("PROV\u{0009}zz\u{0009}61\u{0009}61\u{0009}1\u{0009}61\u{0009}61"),
        String::from("PROV\u{0009}61\u{0009}zz\u{0009}61\u{0009}1\u{0009}61\u{0009}61"),
        String::from("PROV\u{0009}61\u{0009}61\u{0009}zz\u{0009}1\u{0009}61\u{0009}61"),
        String::from("PROV\u{0009}61\u{0009}61\u{0009}61\u{0009}x\u{0009}61\u{0009}61"),
        String::from("PROV\u{0009}61\u{0009}61\u{0009}61\u{0009}1\u{0009}zz\u{0009}61"),
        String::from("PROV\u{0009}61\u{0009}61\u{0009}61\u{0009}1\u{0009}61\u{0009}zz"),
        String::from("TORTURE"),
        String::from("TORTURE\u{0009}-O99"),
        String::from("CAPS"),
        String::from("CAPS\u{0009}bad"),
        String::from("XFAIL"),
        String::from("XFAIL\u{0009}zz"),
        String::from("SKIP"),
        String::from("SKIP\u{0009}zz"),
        String::from("TAGS"),
        String::from("TAGS\u{0009}bad"),
        String::from("EQUIV"),
        String::from("EQUIV\u{0009}zz"),
        String::from("FILE\u{0009}61"),
        String::from("FILE\u{0009}zz\u{0009}61"),
        String::from("FILE\u{0009}61\u{0009}zz"),
        String::from("STEP_WRITE\u{0009}61"),
        String::from("STEP_WRITE\u{0009}zz\u{0009}61"),
        String::from("STEP_WRITE\u{0009}61\u{0009}zz"),
        String::from("STEP_CC\u{0009}61"),
        String::from("STEP_CC\u{0009}zz\u{0009}0\u{0009}61"),
        String::from("STEP_CC\u{0009}-\u{0009}9\u{0009}61"),
        String::from("STEP_CC\u{0009}-\u{0009}0\u{0009}zz"),
        String::from("STEP_COBOL\u{0009}short"),
        String::from("STEP_COBOL_ENV\u{0009}-"),
        String::from("STEP_COBOL_ENV"),
        format!("{base_cobol}\u{000a}STEP_COBOL_ENV\u{0009}nocolon"),
        format!("{base_cobol}\u{000a}STEP_COBOL_ENV\u{0009}zz:61"),
        format!("{base_cobol}\u{000a}STEP_COBOL_ENV\u{0009}61:zz"),
        String::from("STEP_RUN\u{0009}short"),
        String::from("STEP_RUN_FILE\u{0009}61\u{0009}ignore\u{0009}"),
        String::from("STEP_RUN_FILE\u{0009}61"),
        format!("{base_run}\u{000a}STEP_RUN_FILE\u{0009}zz\u{0009}ignore\u{0009}"),
        format!("{base_run}\u{000a}STEP_RUN_FILE\u{0009}61\u{0009}bad\u{0009}"),
        String::from("UNKNOWN_TAG"),
    ];
    for rec in &body_errors {
        let doc = format!("{hdr}\u{000a}TEST\u{0009}61\u{000a}{rec}\u{000a}END_TEST");
        assert!(decode_manifest_bundle(&doc).is_err(), "expected err: {rec}");
    }

    assert_step_column_mutations_fail(hdr, base_cobol, base_run);
}

/// Mutates each column of `STEP_COBOL` and `STEP_RUN` to verify all field error branches.
///
/// # Arguments
///
/// * `hdr` - Test `&str` hdr argument.
/// * `base_cobol` - Test `&str` base cobol argument.
/// * `base_run` - Test `&str` base run argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_step_column_mutations_fail(hdr: &str, base_cobol: &str, base_run: &str) {
    let cobol_cols: Vec<&str> = base_cobol.split('\u{0009}').collect();
    for (idx, bad_val) in [
        (1, "bad"),
        (2, "bad"),
        (3, "nope"),
        (4, "-O9"),
        (5, "zz"),
        (5, "626164"),
        (6, "zz"),
        (7, "zz"),
        (8, "zz"),
        (9, "zz"),
        (10, "zz"),
        (11, "zz"),
        (12, "zz"),
        (13, "9"),
        (14, "baddiag"),
        (14, "61:x:error:61"),
        (14, "zz:1:error:61"),
        (14, "61:1:bad:61"),
        (14, "61:1:error:zz"),
        (15, "zz"),
        (16, "9"),
        (17, "zz"),
    ] {
        let mut c = cobol_cols.clone();
        if let Some(slot) = c.get_mut(idx) {
            *slot = bad_val;
        }
        let line = c.join("\u{0009}");
        let doc = format!("{hdr}\u{000a}TEST\u{0009}61\u{000a}{line}\u{000a}END_TEST");
        assert!(decode_manifest_bundle(&doc).is_err());
    }

    let run_cols: Vec<&str> = base_run.split('\u{0009}').collect();
    for (idx, bad_val) in [
        (1, "zz"),
        (2, "9"),
        (3, "zz"),
        (4, "zz"),
        (5, "bad"),
        (6, "x"),
        (7, "bad"),
        (9, "bad"),
        (11, "x"),
    ] {
        let mut c = run_cols.clone();
        if let Some(slot) = c.get_mut(idx) {
            *slot = bad_val;
        }
        let line = c.join("\u{0009}");
        let doc = format!("{hdr}\u{000a}TEST\u{0009}61\u{000a}{line}\u{000a}END_TEST");
        assert!(decode_manifest_bundle(&doc).is_err());
    }
}

/// Exercises every constructor, accessor, and merge branch in `ids` and `span`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strong_typed_ids_and_spans_roundtrip() -> Result<()> {
    assert_eq!(FileId::new(4).as_u32(), 4);
    assert!(ExpansionId::ROOT.is_root());
    assert!(!ExpansionId::new(2).is_root());
    assert_eq!(ExpansionId::new(2).as_u32(), 2);
    assert_eq!(SymbolId::new(9).as_u32(), 9);
    assert_eq!(ScopeId::new(3).as_u32(), 3);
    assert_eq!(ProgramUnitId::new(1).as_u32(), 1);
    assert_eq!(DataItemId::new(7).as_u32(), 7);
    assert_eq!(ProcedureId::new(5).as_u32(), 5);
    assert_eq!(FileConnectorId::new(6).as_u32(), 6);
    assert_eq!(ReportId::new(8).as_u32(), 8);

    assert_eq!(ByteOffset::ZERO.as_u32(), 0);
    assert_eq!(ByteLength::ZERO.as_u32(), 0);
    let advanced = ByteOffset::new(10).checked_advance(ByteLength::new(5))?;
    assert_eq!(advanced.as_u32(), 15);
    assert_eq!(advanced.checked_sub(ByteLength::new(5))?.as_u32(), 10);
    assert!(
        ByteOffset::new(u32::MAX)
            .checked_advance(ByteLength::new(1))
            .is_err()
    );
    assert!(ByteOffset::new(3).checked_sub(ByteLength::new(4)).is_err());

    let len_sum = ByteLength::new(7).checked_add(ByteLength::new(8))?;
    assert_eq!(len_sum.as_u32(), 15);
    assert_eq!(len_sum.checked_sub(ByteLength::new(8))?.as_u32(), 7);
    assert!(
        ByteLength::new(u32::MAX)
            .checked_add(ByteLength::new(1))
            .is_err()
    );
    assert!(ByteLength::new(2).checked_sub(ByteLength::new(3)).is_err());

    assert_eq!(LineNumber::ONE.get(), 1);
    assert_eq!(LineNumber::from_zero_based(0).get(), 1);
    assert_eq!(LineNumber::from_zero_based(4).get(), 5);
    assert_eq!(LineNumber::try_from_one_based(42)?.get(), 42);
    assert!(LineNumber::try_from_one_based(0).is_err());

    assert_eq!(ColumnNumber::ONE.get(), 1);
    assert_eq!(ColumnNumber::from_zero_based(0).get(), 1);
    assert_eq!(ColumnNumber::from_zero_based(9).get(), 10);
    assert_eq!(ColumnNumber::try_from_one_based(12)?.get(), 12);
    assert!(ColumnNumber::try_from_one_based(0).is_err());

    let sp_a = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(10),
        ByteLength::new(4),
        ExpansionId::ROOT,
    );
    let sp_b = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(20),
        ByteLength::new(5),
        ExpansionId::ROOT,
    );
    let sp_inner = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(11),
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let sp_other_file = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(0),
        ByteLength::new(3),
        ExpansionId::ROOT,
    );
    assert_eq!(sp_a.merge(sp_b).start.as_u32(), 10);
    assert_eq!(sp_a.merge(sp_b).len.as_u32(), 15);
    assert_eq!(sp_b.merge(sp_a).start.as_u32(), 10);
    assert_eq!(sp_b.merge(sp_a).len.as_u32(), 15);
    assert_eq!(sp_a.merge(sp_inner).len.as_u32(), 4);
    assert_eq!(sp_a.merge(sp_other_file), sp_a);

    let loc = ResolvedLocation {
        file_path: String::from("prog.cob"),
        line: LineNumber::try_from_one_based(7)?,
        column: ColumnNumber::try_from_one_based(8)?,
    };
    assert_eq!(loc.to_header_prefix(), "prog.cob:7:8");
    Ok(())
}

/// Exercises every constructor, accessor, and validation branch in `bounds`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strong_typed_bounds_and_file_status_roundtrip() -> Result<()> {
    assert_eq!(LevelNumber::parse(1)?.as_u8(), 1);
    assert_eq!(LevelNumber::parse(49)?.as_u8(), 49);
    assert_eq!(LevelNumber::parse(66)?.as_u8(), 66);
    assert_eq!(LevelNumber::parse(77)?.as_u8(), 77);
    assert_eq!(LevelNumber::parse(78)?.as_u8(), 78);
    assert_eq!(LevelNumber::parse(88)?.as_u8(), 88);
    assert!(LevelNumber::parse(0).is_err());
    assert!(LevelNumber::parse(50).is_err());
    assert!(LevelNumber::parse(99).is_err());

    assert_eq!(DigitCount::ONE.get(), 1);
    let d18 = DigitCount::try_new(18)?.validate_for_dialect(DigitCount::MAX_COBOL85_DIGITS)?;
    assert_eq!(d18.get(), 18);
    let d38 = DigitCount::try_new(38)?.validate_for_dialect(DigitCount::MAX_ISO_DIGITS)?;
    assert_eq!(d38.get(), 38);
    assert!(
        d38.validate_for_dialect(DigitCount::MAX_COBOL85_DIGITS)
            .is_err()
    );
    assert!(DigitCount::try_new(0).is_err());
    assert!(DigitCount::try_new(39).is_err());

    assert_eq!(ScaleFactor::ZERO.get(), 0);
    assert_eq!(ScaleFactor::try_new(-5)?.get(), -5);
    assert_eq!(ScaleFactor::try_new(12)?.get(), 12);
    assert!(ScaleFactor::try_new(-39).is_err());
    assert!(ScaleFactor::try_new(39).is_err());

    assert_eq!(CobolExitCode::SUCCESS.as_u8(), 0);
    assert_eq!(CobolExitCode::ERROR.as_u8(), 1);
    assert_eq!(CobolExitCode::UNIMPLEMENTED.as_u8(), 78);
    assert_eq!(CobolExitCode::new(42).as_u8(), 42);

    assert_eq!(FileStatusKind::ALL.len(), 28);
    for &kind in FileStatusKind::ALL {
        let code = FileStatusCode::from_kind(kind);
        assert_eq!(kind.code(), code);
        assert_eq!(code.kind(), Some(kind));
        assert_eq!(FileStatusCode::try_from_ascii(*code.as_bytes())?, code);
        assert_eq!(code.as_str().len(), 2);
    }
    let custom_status = FileStatusCode::try_from_ascii(*b"99")?;
    assert_eq!(custom_status.kind(), None);
    assert!(FileStatusKind::Success00.code().is_success());
    assert!(!FileStatusKind::FileNotFound35.code().is_success());
    assert!(FileStatusCode::try_from_ascii(*b" 0").is_err());
    assert!(FileStatusCode::try_from_ascii(*b"0 ").is_err());

    assert_eq!(ResourceLimitKind::ALL.len(), 6);
    for &rk in ResourceLimitKind::ALL {
        let err = CoblangError::ResourceLimitExceeded {
            resource: rk,
            limit: 10,
            observed: 11,
        };
        assert!(err.to_string().contains(rk.as_str()));
    }
    Ok(())
}

/// Exercises all [`LlvmToolchainVersion`] accessors, banners, and env-var keys.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_toolchain_version_domain_accessors() {
    assert_eq!(
        LlvmToolchainVersion::ALL,
        &[LlvmToolchainVersion::V20, LlvmToolchainVersion::V23]
    );
    assert_eq!(LlvmToolchainVersion::V20.major(), 20);
    assert_eq!(LlvmToolchainVersion::V23.major(), 23);
    assert_eq!(LlvmToolchainVersion::V20.as_str(), "20");
    assert_eq!(LlvmToolchainVersion::V23.as_str(), "23");
    assert_eq!(LlvmToolchainVersion::V20.feature_flag(), "llvm-20");
    assert_eq!(LlvmToolchainVersion::V23.feature_flag(), "llvm-23");
    assert_eq!(
        LlvmToolchainVersion::V20.mlir_prefix_env_var(),
        "MLIR_SYS_200_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.mlir_prefix_env_var(),
        "MLIR_SYS_230_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.llvm_prefix_env_var(),
        "LLVM_SYS_201_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.llvm_prefix_env_var(),
        "LLVM_SYS_231_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.tablegen_prefix_env_var(),
        "TABLEGEN_200_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.tablegen_prefix_env_var(),
        "TABLEGEN_230_PREFIX"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.version_banner_tag(),
        "[MLIR/LLVM 20]"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.version_banner_tag(),
        "[MLIR/LLVM 23]"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.dwarf_producer(),
        "coblang 0.0.2 [MLIR/LLVM 20]"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.dwarf_producer(),
        "coblang 0.0.2 [MLIR/LLVM 23]"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.info_compiler_label(),
        "coblang MLIR/LLVM 20 COBOL compiler"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.info_compiler_label(),
        "coblang MLIR/LLVM 23 COBOL compiler"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.func_passthrough_attr_key(),
        "passthrough"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.func_passthrough_attr_key(),
        "llvm.passthrough"
    );
    assert_eq!(
        LlvmToolchainVersion::V20.info_backend_line(),
        "  backend          : MLIR + LLVM 20 native codegen"
    );
    assert_eq!(
        LlvmToolchainVersion::V23.info_backend_line(),
        "  backend          : MLIR + LLVM 23 native codegen"
    );
}

/// Exercises [`LlvmToolchainVersion`] major-number, `llvm-config --version`, and selector parsers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llvm_toolchain_version_domain_roundtrip() -> Result<()> {
    assert_eq!(
        LlvmToolchainVersion::from_major(20)?,
        LlvmToolchainVersion::V20
    );
    assert_eq!(
        LlvmToolchainVersion::from_major(23)?,
        LlvmToolchainVersion::V23
    );
    assert!(LlvmToolchainVersion::from_major(21).is_err());
    assert_eq!(
        LlvmToolchainVersion::parse_llvm_config_version("20.1.8\n")?,
        LlvmToolchainVersion::V20
    );
    assert_eq!(
        LlvmToolchainVersion::parse_llvm_config_version("23.1.6git")?,
        LlvmToolchainVersion::V23
    );
    assert!(LlvmToolchainVersion::parse_llvm_config_version("20").is_err());
    assert!(LlvmToolchainVersion::parse_llvm_config_version("xx.1.0").is_err());
    assert!(LlvmToolchainVersion::parse_llvm_config_version("22.1.8").is_err());
    for sel20 in ["20", "llvm-20", "LLVM20", "mlir-20", "mlir20"] {
        assert_eq!(
            LlvmToolchainVersion::parse_selector(sel20)?,
            LlvmToolchainVersion::V20
        );
    }
    for sel23 in [" 23 ", "llvm-23", "LLVM23", "mlir-23", "mlir23"] {
        assert_eq!(
            LlvmToolchainVersion::parse_selector(sel23)?,
            LlvmToolchainVersion::V23
        );
    }
    assert!(LlvmToolchainVersion::parse_selector("llvm-19").is_err());

    Ok(())
}

/// Exercises Phase 1 optimization domain types (`IoSlabCapacity`, `PackedByteLen`,
/// `SpeedupRatioCeiling`, `LlvmPassPipelinePreset`, and `StorageLinkageScope`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn optimization_and_benchmark_domain_types_roundtrip() -> Result<()> {
    assert_eq!(IoSlabCapacity::DEFAULT_64_KIB.get(), 65_536);
    assert_eq!(IoSlabCapacity::try_new(64)?.get(), 64);
    assert_eq!(IoSlabCapacity::try_new(1_048_576)?.get(), 1_048_576);
    assert!(IoSlabCapacity::try_new(63).is_err());
    assert!(IoSlabCapacity::try_new(1_048_577).is_err());

    let p1 = PackedByteLen::try_new(1)?;
    assert_eq!(p1.get(), 1);
    assert_eq!(p1.max_decimal_digits(), 1);
    assert!(p1.fits_in_i128());

    let p19 = PackedByteLen::try_new(19)?;
    assert_eq!(p19.max_decimal_digits(), 37);
    assert!(p19.fits_in_i128());

    let p20 = PackedByteLen::try_new(20)?;
    assert_eq!(p20.max_decimal_digits(), 39);
    assert!(!p20.fits_in_i128());
    assert_eq!(PackedByteLen::try_new(32)?.get(), 32);
    assert!(PackedByteLen::try_new(0).is_err());
    assert!(PackedByteLen::try_new(33).is_err());

    let ceil = SpeedupRatioCeiling::try_new(1.0)?;
    assert!((ceil.get() - 1.0).abs() < f64::EPSILON);
    assert!(!ceil.is_exceeded_by(0.85));
    assert!(!ceil.is_exceeded_by(1.0));
    assert!(ceil.is_exceeded_by(1.01));
    assert!(ceil.is_exceeded_by(f64::NAN));
    assert!(ceil.is_exceeded_by(f64::INFINITY));
    assert!(SpeedupRatioCeiling::try_new(0.0).is_err());
    assert!(SpeedupRatioCeiling::try_new(-0.5).is_err());
    assert!(SpeedupRatioCeiling::try_new(f64::NAN).is_err());
    assert!(SpeedupRatioCeiling::try_new(f64::INFINITY).is_err());

    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O0).pipeline_str(),
        None
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O1).pipeline_str(),
        Some("default<O1>")
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O2).pipeline_str(),
        Some("default<O2>")
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::O3).pipeline_str(),
        Some("default<O3>")
    );
    assert_eq!(
        LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::Os).pipeline_str(),
        Some("default<O2>")
    );
    assert!(!LlvmPassPipelinePreset::DefaultO2.requires_optsize_attr());
    assert!(LlvmPassPipelinePreset::DefaultOs.requires_optsize_attr());

    assert!(StorageLinkageScope::ModuleInternalSingleImage.is_module_internal());
    assert!(!StorageLinkageScope::ExternallyVisibleShared.is_module_internal());
    Ok(())
}

/// Exercises MSVC, target-triple, data-model, linker/compiler, debug-info, CPU, LTO, and stack-reserve types.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_target_and_lto_domain_types_roundtrip() {
    assert_eq!(
        TargetOsFamily::from_target_triple("x86_64-pc-windows-msvc"),
        TargetOsFamily::Windows
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("aarch64-apple-darwin"),
        TargetOsFamily::MacOs
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("arm64-apple-macosx15.0.0"),
        TargetOsFamily::MacOs
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("x86_64-unknown-linux-gnu"),
        TargetOsFamily::Linux
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("x86_64-unknown-freebsd"),
        TargetOsFamily::OtherUnix
    );

    assert_eq!(TargetOsFamily::Windows.default_exe_extension(), "exe");
    assert_eq!(TargetOsFamily::Linux.default_exe_extension(), "");
    assert_eq!(TargetOsFamily::Windows.default_module_extension(), "dll");
    assert_eq!(TargetOsFamily::MacOs.default_module_extension(), "dylib");
    assert_eq!(TargetOsFamily::Linux.default_module_extension(), "so");
    assert_eq!(TargetOsFamily::Windows.default_object_extension(), "obj");
    assert_eq!(TargetOsFamily::MacOs.default_object_extension(), "o");

    assert_eq!(
        TargetObjectFormat::from_target_triple("x86_64-pc-windows-msvc"),
        TargetObjectFormat::Coff
    );
    assert_eq!(
        TargetObjectFormat::from_target_triple("aarch64-apple-darwin"),
        TargetObjectFormat::MachO
    );
    assert_eq!(
        TargetObjectFormat::from_target_triple("x86_64-unknown-linux-gnu"),
        TargetObjectFormat::Elf
    );
    assert!(TargetObjectFormat::Coff.is_coff());
    assert!(!TargetObjectFormat::Elf.is_coff());

    assert_eq!(
        TargetArch::from_target_triple("x86_64-pc-windows-msvc"),
        TargetArch::X86_64
    );
    assert_eq!(
        TargetArch::from_target_triple("amd64-unknown-freebsd"),
        TargetArch::X86_64
    );
    assert_eq!(
        TargetArch::from_target_triple("aarch64-pc-windows-msvc"),
        TargetArch::Aarch64
    );
    assert_eq!(
        TargetArch::from_target_triple("arm64-apple-darwin"),
        TargetArch::Aarch64
    );
    assert_eq!(
        TargetArch::from_target_triple("riscv64gc-unknown-linux-gnu"),
        TargetArch::Riscv64
    );
    assert_eq!(
        TargetArch::from_target_triple("sparc64-unknown-linux-gnu"),
        TargetArch::Other
    );
    assert_eq!(TargetArch::X86_64.msvc_machine_flag(), "/MACHINE:X64");
    assert_eq!(TargetArch::Other.msvc_machine_flag(), "/MACHINE:X64");
    assert_eq!(TargetArch::Aarch64.msvc_machine_flag(), "/MACHINE:ARM64");

    assert_eq!(
        TargetDataModel::from_target_triple("x86_64-pc-windows-msvc"),
        TargetDataModel::Llp64
    );
    assert_eq!(
        TargetDataModel::from_target_triple("x86_64-unknown-linux-gnu"),
        TargetDataModel::Lp64
    );
    assert_eq!(TargetDataModel::Llp64.c_long_byte_width(), 4);
    assert_eq!(TargetDataModel::Lp64.c_long_byte_width(), 8);

    assert!(!LinkerFlavor::UnixCc.is_msvc_style());
    assert!(LinkerFlavor::MsvcLink.is_msvc_style());
    assert!(LinkerFlavor::LldLink.is_msvc_style());

    assert!(!CCompilerFlavor::PosixCc.is_msvc_style());
    assert!(CCompilerFlavor::MsvcCl.is_msvc_style());
    assert!(CCompilerFlavor::ClangCl.is_msvc_style());
}

/// Exercises runtime link strategy, CRT linkage, debug-info format, CPU target, LTO, and stack-reserve types.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_crt_debug_cpu_lto_and_stack_roundtrip() -> Result<()> {
    assert_ne!(
        RuntimeLinkStrategy::DynamicRuntime,
        RuntimeLinkStrategy::StaticRuntime
    );
    assert_ne!(
        RuntimeLinkStrategy::StaticRuntime,
        RuntimeLinkStrategy::CrossLangThinLto
    );

    assert_eq!(MsvcCrtLinkage::DynamicMd.cl_flag(), "/MD");
    assert_eq!(MsvcCrtLinkage::StaticMt.cl_flag(), "/MT");

    assert_eq!(
        DebugInfoFormat::default_for_object_format(TargetObjectFormat::Coff),
        DebugInfoFormat::CodeViewPdb
    );
    assert_eq!(
        DebugInfoFormat::default_for_object_format(TargetObjectFormat::Elf),
        DebugInfoFormat::DwarfV4
    );
    assert_eq!(DebugInfoFormat::None.label(), "None");
    assert_eq!(DebugInfoFormat::DwarfV4.label(), "DWARF-v4");
    assert_eq!(DebugInfoFormat::DwarfV5.label(), "DWARF-v5");
    assert_eq!(DebugInfoFormat::CodeViewPdb.label(), "CodeView-PDB");

    assert_eq!(
        TargetCpuSpec::parse_cli_value("native")?,
        TargetCpuSpec::NativeHost
    );
    assert_eq!(
        TargetCpuSpec::parse_cli_value("baseline")?,
        TargetCpuSpec::BaselineForTriple
    );
    assert_eq!(
        TargetCpuSpec::parse_cli_value("default")?,
        TargetCpuSpec::BaselineForTriple
    );
    assert_eq!(
        TargetCpuSpec::parse_cli_value(" x86-64-v3 ")?,
        TargetCpuSpec::ExplicitCpu(String::from("x86-64-v3"))
    );
    assert!(TargetCpuSpec::parse_cli_value("   ").is_err());
    assert!(TargetCpuSpec::parse_cli_value("bad\0cpu").is_err());

    assert_eq!(LtoMode::parse_cli_flag("-fno-lto")?, LtoMode::Disabled);
    assert_eq!(LtoMode::parse_cli_flag("-flto=thin")?, LtoMode::Thin);
    assert_eq!(LtoMode::parse_cli_flag("-flto")?, LtoMode::Fat);
    assert_eq!(LtoMode::parse_cli_flag("-flto=full")?, LtoMode::Fat);
    assert_eq!(LtoMode::parse_cli_flag("-flto=fat")?, LtoMode::Fat);
    assert!(LtoMode::parse_cli_flag("-flto=bogus").is_err());
    assert_eq!(LtoMode::Disabled.label(), "NoLTO");
    assert_eq!(LtoMode::Thin.label(), "ThinLTO");
    assert_eq!(LtoMode::Fat.label(), "FatLTO");

    assert_eq!(StackReserveBytes::DEFAULT_8_MIB.get(), 8_388_608);
    assert_eq!(
        StackReserveBytes::DEFAULT_8_MIB.to_msvc_link_arg(),
        "/STACK:8388608"
    );
    assert_eq!(
        StackReserveBytes::DEFAULT_8_MIB.to_wasm_page_aligned_bytes(),
        8_388_608
    );
    assert_eq!(
        StackReserveBytes::DEFAULT_8_MIB.to_wasm_ld_z_arg(),
        "stack-size=8388608"
    );
    assert_eq!(
        StackReserveBytes::try_new(65_537)?.to_wasm_page_aligned_bytes(),
        131_072
    );
    assert_eq!(StackReserveBytes::try_new(65_536)?.get(), 65_536);
    assert_eq!(
        StackReserveBytes::try_new(1_073_741_824)?.get(),
        1_073_741_824
    );
    assert!(StackReserveBytes::try_new(65_535).is_err());
    assert!(StackReserveBytes::try_new(1_073_741_825).is_err());
    Ok(())
}

/// Exercises WebAssembly target classification, `PointerByteWidth`, `Ilp32` data model, and `-Oz` pass presets.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_target_classification_and_oz_roundtrip() {
    let oz_preset = LlvmPassPipelinePreset::from_opt_level(OptimizationLevel::Oz);
    assert_eq!(oz_preset, LlvmPassPipelinePreset::DefaultOz);
    assert_eq!(oz_preset.pipeline_str(), Some("default<O2>"));
    assert!(oz_preset.requires_optsize_attr());
    assert!(oz_preset.requires_minsize_attr());
    assert!(!LlvmPassPipelinePreset::DefaultOs.requires_minsize_attr());

    assert_eq!(
        PointerByteWidth::from_target_triple("wasm32-wasip1"),
        PointerByteWidth::Bytes4
    );
    assert_eq!(
        PointerByteWidth::from_target_triple("wasm64-unknown-unknown"),
        PointerByteWidth::Bytes8
    );
    assert_eq!(
        (
            PointerByteWidth::Bytes4.as_u8(),
            PointerByteWidth::Bytes4.as_u32(),
            PointerByteWidth::Bytes4.as_usize(),
            PointerByteWidth::Bytes4.bit_width()
        ),
        (4, 4, 4, 32)
    );
    assert_eq!(
        (
            PointerByteWidth::Bytes8.as_u8(),
            PointerByteWidth::Bytes8.as_u32(),
            PointerByteWidth::Bytes8.as_usize(),
            PointerByteWidth::Bytes8.bit_width()
        ),
        (8, 8, 8, 64)
    );

    assert_eq!(
        TargetOsFamily::from_target_triple("wasm32-wasip1"),
        TargetOsFamily::Wasi
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("wasm32-wasip2"),
        TargetOsFamily::Wasi
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("wasm32-unknown-unknown"),
        TargetOsFamily::WasmFreestanding
    );
    assert_eq!(
        TargetOsFamily::from_target_triple("wasm64-unknown-unknown"),
        TargetOsFamily::WasmFreestanding
    );
    for os in [TargetOsFamily::Wasi, TargetOsFamily::WasmFreestanding] {
        assert!(os.is_wasm_family());
        assert_eq!(os.default_exe_extension(), "wasm");
        assert_eq!(os.default_module_extension(), "wasm");
        assert_eq!(os.default_object_extension(), "o");
    }
    assert!(!TargetOsFamily::Linux.is_wasm_family());
    assert_eq!(
        TargetObjectFormat::from_target_triple("wasm32-wasip1"),
        TargetObjectFormat::Wasm
    );
    assert_eq!(
        TargetObjectFormat::from_target_triple("wasm32-unknown-unknown"),
        TargetObjectFormat::Wasm
    );
    assert!(TargetObjectFormat::Wasm.is_wasm());
    assert!(!TargetObjectFormat::Elf.is_wasm());
    assert_eq!(
        DebugInfoFormat::default_for_object_format(TargetObjectFormat::Wasm),
        DebugInfoFormat::DwarfV4
    );
}

/// Exercises `TargetArch`, `TargetDataModel::Ilp32`, `LinkerFlavor::WasmLd`, `WasmTargetTripleKind`, and `WasmExecutionModel`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_arch_data_model_and_execution_model_roundtrip() -> Result<()> {
    assert_eq!(
        TargetArch::from_target_triple("wasm32-wasip1"),
        TargetArch::Wasm32
    );
    assert_eq!(
        TargetArch::from_target_triple("wasm64-unknown-unknown"),
        TargetArch::Wasm64
    );
    assert!(TargetArch::Wasm32.is_wasm());
    assert!(TargetArch::Wasm64.is_wasm());
    assert!(!TargetArch::X86_64.is_wasm());
    assert_eq!(TargetArch::Wasm32.msvc_machine_flag(), "/MACHINE:X64");
    assert_eq!(TargetArch::Wasm64.msvc_machine_flag(), "/MACHINE:X64");

    assert_eq!(
        TargetDataModel::from_target_triple("wasm32-wasip1"),
        TargetDataModel::Ilp32
    );
    assert_eq!(
        TargetDataModel::from_target_triple("wasm64-unknown-unknown"),
        TargetDataModel::Lp64
    );
    assert_eq!(TargetDataModel::Ilp32.c_long_byte_width(), 4);
    assert_eq!(
        TargetDataModel::Ilp32.pointer_byte_width(),
        PointerByteWidth::Bytes4
    );
    assert_eq!(TargetDataModel::Ilp32.usize_bit_width(), 32);
    assert_eq!(
        TargetDataModel::Lp64.pointer_byte_width(),
        PointerByteWidth::Bytes8
    );
    assert_eq!(TargetDataModel::Llp64.usize_bit_width(), 64);
    assert!(LinkerFlavor::WasmLd.is_wasm_ld());
    assert!(!LinkerFlavor::WasmLd.is_msvc_style());
    assert!(!LinkerFlavor::UnixCc.is_wasm_ld());

    for &kind in WasmTargetTripleKind::ALL {
        assert_eq!(
            WasmTargetTripleKind::parse_triple(kind.canonical_triple_str())?,
            kind
        );
        assert_ne!(kind.llvm_target_triple_str(), "");
    }
    assert_eq!(
        WasmTargetTripleKind::parse_triple("wasm32-wasi")?,
        WasmTargetTripleKind::Wasm32Wasip1
    );
    assert_eq!(
        WasmTargetTripleKind::parse_triple("wasm32-wasi-threads")?,
        WasmTargetTripleKind::Wasm32Wasip1Threads
    );
    assert!(WasmTargetTripleKind::Wasm64UnknownUnknown.is_memory64());
    assert!(!WasmTargetTripleKind::Wasm32Wasip1.is_memory64());
    assert!(WasmTargetTripleKind::Wasm32Wasip1Threads.is_threaded());
    assert!(!WasmTargetTripleKind::Wasm32Wasip1.is_threaded());
    assert!(WasmTargetTripleKind::parse_triple("x86_64-unknown-linux-gnu").is_err());

    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip1, false),
        WasmExecutionModel::WasiCommand
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip1, true),
        WasmExecutionModel::WasiReactor
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip2, false),
        WasmExecutionModel::WasiP2Component
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32Wasip2, true),
        WasmExecutionModel::WasiReactor
    );
    assert_eq!(
        WasmExecutionModel::default_for_target(WasmTargetTripleKind::Wasm32UnknownUnknown, false),
        WasmExecutionModel::FreestandingReactor
    );
    assert!(WasmExecutionModel::WasiCommand.requires_command_main());
    assert!(WasmExecutionModel::WasiP2Component.requires_command_main());
    assert!(!WasmExecutionModel::WasiReactor.requires_command_main());
    assert!(!WasmExecutionModel::FreestandingReactor.requires_command_main());
    Ok(())
}

/// Exercises `WasmFeatureProfile`, `WasmFeatureSet`, `WasmOptMode`, and `WasmMemoryPages` bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_feature_profiles_and_memory_pages_roundtrip() -> Result<()> {
    for (cli, expected) in [
        ("mvp", WasmFeatureProfile::Mvp),
        ("modern", WasmFeatureProfile::ModernBaseline),
        ("max-perf", WasmFeatureProfile::HighPerfSimdTailCall),
        ("threads", WasmFeatureProfile::ThreadsSharedMem),
        ("memory64", WasmFeatureProfile::Memory64Simd),
    ] {
        assert_eq!(WasmFeatureProfile::parse_cli_value(cli)?, expected);
    }
    assert!(WasmFeatureProfile::parse_cli_value("invalid-profile").is_err());

    for (triple_kind, opt, expected) in [
        (
            WasmTargetTripleKind::Wasm64UnknownUnknown,
            OptimizationLevel::O0,
            WasmFeatureProfile::Memory64Simd,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1Threads,
            OptimizationLevel::O0,
            WasmFeatureProfile::ThreadsSharedMem,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            OptimizationLevel::O3,
            WasmFeatureProfile::HighPerfSimdTailCall,
        ),
        (
            WasmTargetTripleKind::Wasm32Wasip1,
            OptimizationLevel::Oz,
            WasmFeatureProfile::ModernBaseline,
        ),
    ] {
        assert_eq!(
            WasmFeatureProfile::default_for_target(triple_kind, opt),
            expected
        );
    }

    let mvp_set = WasmFeatureSet::from_profile(WasmFeatureProfile::Mvp);
    assert_eq!(mvp_set.to_llvm_feature_csv(), "");
    assert_eq!(mvp_set.to_wasm_opt_flags(), Vec::<&str>::new());

    let mut set = WasmFeatureSet::from_profile(WasmFeatureProfile::ThreadsSharedMem);
    assert!(set.contains(WasmSubtargetFeature::Atomics));
    assert!(
        WasmFeatureSet::from_profile(WasmFeatureProfile::Memory64Simd)
            .contains(WasmSubtargetFeature::Memory64)
    );
    for flag in [
        "-mbulk-memory",
        "-mno-bulk-memory",
        "-msign-ext",
        "-mno-sign-ext",
        "-mmutable-globals",
        "-mno-mutable-globals",
        "-mnontrapping-fptoint",
        "-mno-nontrapping-fptoint",
        "-mmultivalue",
        "-mno-multivalue",
        "-mextended-const",
        "-mno-extended-const",
        "-mreference-types",
        "-mno-reference-types",
        "-msimd128",
        "-mno-simd128",
        "-mrelaxed-simd",
        "-mno-relaxed-simd",
        "-mtail-call",
        "-mno-tail-call",
        "-matomics",
        "-mno-atomics",
        "-mexception-handling",
        "-mno-exception-handling",
        "-mmemory64",
        "-mno-memory64",
    ] {
        assert!(set.apply_cli_toggle(flag));
    }
    assert!(!set.apply_cli_toggle("-mavx512f"));
    for &feat in WasmSubtargetFeature::ALL {
        set.enable(feat);
    }
    assert_eq!(
        set.to_wasm_opt_flags().len(),
        WasmSubtargetFeature::ALL.len()
    );
    assert!(set.to_llvm_feature_csv().contains("+relaxed-simd"));
    assert_ne!(WasmOptMode::Auto, WasmOptMode::Required);
    assert_ne!(WasmOptMode::Required, WasmOptMode::Disabled);
    Ok(())
}

/// Exercises `WasmMemoryPages` validation and byte calculations across `Wasm32` and `Wasm64`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_memory_pages_bounds_roundtrip() -> Result<()> {
    assert_eq!(WasmMemoryPages::DEFAULT_WASM32.initial_pages(), 256);
    assert_eq!(WasmMemoryPages::DEFAULT_WASM32.max_pages(), 16_384);
    assert_eq!(
        WasmMemoryPages::DEFAULT_WASM32.initial_bytes(),
        256 * 65_536
    );
    assert_eq!(WasmMemoryPages::DEFAULT_WASM32.max_bytes(), 16_384 * 65_536);
    assert!(!WasmMemoryPages::DEFAULT_WASM32.is_memory64());
    assert!(WasmMemoryPages::DEFAULT_WASM64.is_memory64());
    assert_eq!(
        WasmMemoryPages::try_new(1, 65_536, false)?.max_pages(),
        65_536
    );
    assert_eq!(
        WasmMemoryPages::try_new(1, 131_072, true)?.max_pages(),
        131_072
    );
    assert!(WasmMemoryPages::try_new(0, 16, false).is_err());
    assert!(WasmMemoryPages::try_new(32, 16, false).is_err());
    assert!(WasmMemoryPages::try_new(1, 65_537, false).is_err());
    assert!(WasmMemoryPages::try_new(1, 262_145, true).is_err());
    Ok(())
}

/// Custom deterministic host clock callback used in [`host_clock_and_sandbox_pid_roundtrip`].
const fn sample_host_clock() -> (i64, u32) {
    (1_750_000_000, 1_500_000_000)
}

/// Custom freestanding environment lookup callback used in [`host_clock_and_sandbox_pid_roundtrip`].
///
/// # Arguments
///
/// * `key` - Environment variable name queried via [`coblang_common::host_env_var`].
fn sample_host_env_lookup(key: &str) -> Option<String> {
    if key == "COBLANG_SMOKE_CUSTOM_ENV" {
        Some(String::from("sandbox-env-value"))
    } else {
        std::env::var(key).ok()
    }
}

/// Exercises `host_clock` overrides, clamping, monotonic freestanding fallback, and sandbox PID.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn host_clock_and_sandbox_pid_roundtrip() {
    use coblang_common::{
        DEFAULT_FREESTANDING_UNIX_SECS, current_process_id_or_sandbox, current_unix_timestamp_utc,
        host_env_var, next_freestanding_fallback_timestamp, register_host_env_lookup,
        register_host_unix_clock, reset_freestanding_fallback_counter, resolve_wasm_virtual_pid,
        set_static_unix_clock_override, set_wasm_virtual_pid_override,
    };

    reset_freestanding_fallback_counter();
    let (f0_s, f0_n) = next_freestanding_fallback_timestamp();
    let (f1_s, f1_n) = next_freestanding_fallback_timestamp();
    assert_eq!(f0_s, DEFAULT_FREESTANDING_UNIX_SECS);
    assert_eq!(f0_n, 0);
    assert_eq!(f1_s, DEFAULT_FREESTANDING_UNIX_SECS);
    assert_eq!(f1_n, 1_000);

    set_static_unix_clock_override(Some((1_720_000_000, 2_000_000_000)));
    assert_eq!(current_unix_timestamp_utc(), (1_720_000_000, 999_999_999));

    register_host_unix_clock(Some(sample_host_clock));
    assert_eq!(current_unix_timestamp_utc(), (1_750_000_000, 999_999_999));

    register_host_unix_clock(None);
    assert_eq!(current_unix_timestamp_utc(), (1_720_000_000, 999_999_999));

    set_static_unix_clock_override(None);
    let (live_secs, live_nanos) = current_unix_timestamp_utc();
    assert!(live_secs >= DEFAULT_FREESTANDING_UNIX_SECS);
    assert!(live_nanos < 1_000_000_000);
    assert!(current_process_id_or_sandbox() >= 1);

    set_wasm_virtual_pid_override(42);
    set_wasm_virtual_pid_override(0);
    assert_eq!(resolve_wasm_virtual_pid(42, Some("99")), 42);
    assert_eq!(resolve_wasm_virtual_pid(0, Some(" 77 ")), 77);
    assert_eq!(resolve_wasm_virtual_pid(0, Some("0")), 1);
    assert_eq!(resolve_wasm_virtual_pid(0, Some("invalid")), 1);
    assert_eq!(resolve_wasm_virtual_pid(0, None), 1);

    register_host_env_lookup(Some(sample_host_env_lookup));
    assert_eq!(
        host_env_var("COBLANG_SMOKE_CUSTOM_ENV").as_deref(),
        Some("sandbox-env-value")
    );
    register_host_env_lookup(None);
    assert_eq!(host_env_var("COBLANG_SMOKE_CUSTOM_ENV"), None);

    assert_eq!(
        coblang_common::resolve_wasm_temp_dir_with(
            Some(std::ffi::OsStr::new("/sandbox/tmp")),
            false,
        ),
        std::path::PathBuf::from("/sandbox/tmp"),
    );
    assert_eq!(
        coblang_common::resolve_wasm_temp_dir_with(Some(std::ffi::OsStr::new("")), true),
        std::path::PathBuf::from("/tmp"),
    );
    assert_eq!(
        coblang_common::resolve_wasm_temp_dir_with(None, false),
        std::path::PathBuf::from("."),
    );
    assert!(
        !coblang_common::temp_dir_or_wasi_fallback()
            .as_os_str()
            .is_empty()
    );
}

/// Exercises Phase G0 `CoblangError` variants and `StandardEra` chronological domain algebra.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g0_errors_and_standard_eras_roundtrip() {
    let g0_errors = [
        CoblangError::IsamWalJournal {
            path: String::from("acct.isam.wal"),
            frame_index: 2,
            reason: String::from("bad crc32"),
        },
        CoblangError::OsRecordLock {
            path: String::from("acct.isam"),
            offset: 0x4000_0000_0000_0001,
            reason: String::from("EDEADLK"),
        },
        CoblangError::CodepageConversion {
            codepage: String::from("SHIFT_JIS"),
            byte_offset: 3,
            reason: String::from("truncated lead byte"),
        },
        CoblangError::UnsupportedCodepage {
            requested: String::from("KOI8-U"),
            supported_hint: "EBCDIC, ISO-8859, UTF, Shift_JIS, EUC-JP, GB18030, Big5",
        },
        CoblangError::XmlSchemaValidation {
            schema_label: String::from("order.xsd"),
            line: LineNumber::from_one_based_u32_clamped(14),
            reason: String::from("unexpected element"),
        },
        CoblangError::TerminfoDatabase {
            term_name: String::from("xterm"),
            path: String::from("/usr/share/terminfo/78/xterm"),
            reason: String::from("bad magic"),
        },
        CoblangError::ExecPreprocess {
            kind: coblang_common::ExecStatementKind::Sql,
            location: String::from("pay.sqb:22:9"),
            reason: String::from("missing END-EXEC"),
        },
    ];
    for err in &g0_errors {
        assert_ne!(err.to_string(), "");
        assert!(err.source().is_none());
    }

    assert_eq!(StandardEra::ALL.len(), 10);
    let mut prev_year = 0_u16;
    for &era in StandardEra::ALL {
        assert!(era.publication_year() > prev_year);
        prev_year = era.publication_year();
        let dialect = era.to_dialect();
        assert!(dialect.is_standard_cobol());
        assert_eq!(dialect.standard_era(), Some(era));
    }
    for vendor in [
        Dialect::Default,
        Dialect::Ibm,
        Dialect::MicroFocus,
        Dialect::Gnu,
        Dialect::Bs2000,
        Dialect::Acu,
        Dialect::XOpen,
    ] {
        assert!(!vendor.is_standard_cobol());
        assert_eq!(vendor.standard_era(), None);
    }
}

/// Exercises Phase G0 expanded `TargetArch` / `TargetEndianness` triples and `FileLockBatchHint`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g0_target_architectures_and_lock_hints_roundtrip() {
    for (triple, expected_arch, expected_endian, expected_ptr, expected_msvc, expected_dm) in [
        (
            "s390x-unknown-linux-gnu",
            TargetArch::S390x,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "systemz-ibm-zos",
            TargetArch::S390x,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "powerpc64le-unknown-linux-gnu",
            TargetArch::PowerPc64Le,
            TargetEndianness::Little,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "ppc64le-unknown-linux-gnu",
            TargetArch::PowerPc64Le,
            TargetEndianness::Little,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "powerpc64-ibm-aix",
            TargetArch::PowerPc64,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "ppc64-unknown-linux-gnu",
            TargetArch::PowerPc64,
            TargetEndianness::Big,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "riscv64gc-unknown-linux-gnu",
            TargetArch::Riscv64,
            TargetEndianness::Little,
            PointerByteWidth::Bytes8,
            "/MACHINE:X64",
            TargetDataModel::Lp64,
        ),
        (
            "i686-pc-windows-msvc",
            TargetArch::X86,
            TargetEndianness::Little,
            PointerByteWidth::Bytes4,
            "/MACHINE:X86",
            TargetDataModel::Ilp32,
        ),
        (
            "armv7-unknown-linux-gnueabihf",
            TargetArch::Arm32,
            TargetEndianness::Little,
            PointerByteWidth::Bytes4,
            "/MACHINE:ARM",
            TargetDataModel::Ilp32,
        ),
        (
            "thumbv7neon-linux-androideabi",
            TargetArch::Arm32,
            TargetEndianness::Little,
            PointerByteWidth::Bytes4,
            "/MACHINE:ARM",
            TargetDataModel::Ilp32,
        ),
    ] {
        let arch = TargetArch::from_target_triple(triple);
        assert_eq!(arch, expected_arch);
        assert_eq!(arch.endianness(), expected_endian);
        assert_eq!(
            arch.endianness().is_big_endian(),
            expected_endian == TargetEndianness::Big
        );
        assert_eq!(arch.pointer_byte_width(), expected_ptr);
        assert_eq!(arch.msvc_machine_flag(), expected_msvc);
        assert_eq!(TargetDataModel::from_target_triple(triple), expected_dm);
    }

    assert_eq!(FileLockBatchHint::default(), FileLockBatchHint::None);
    assert_ne!(
        FileLockBatchHint::MassUpdate,
        FileLockBatchHint::BulkAddition
    );
}

/// Exercises Phase G0 `CodepageId`, `SanitizerSet`, and WAL/lock/pool/decimal bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g0_codepages_sanitizers_and_bounds_roundtrip() -> Result<()> {
    assert_eq!(CodepageId::ALL.len(), 28);
    for &cp in CodepageId::ALL {
        assert_ne!(cp.canonical_name(), "");
        assert_eq!(CodepageId::from_ccsid(cp.ccsid()), Some(cp));
        assert_eq!(CodepageId::from_alias(cp.canonical_name()), Some(cp));
        assert_eq!(CodepageId::from_alias(&cp.ccsid().to_string()), Some(cp));
        let _ignored = cp.is_ebcdic();
        let _ignored = cp.is_multibyte();
    }
    assert!(CodepageId::Ibm1140.is_ebcdic());
    assert!(!CodepageId::Utf8.is_ebcdic());
    assert!(CodepageId::ShiftJisCp932.is_multibyte());
    assert!(!CodepageId::Windows1252.is_multibyte());
    assert_eq!(
        CodepageId::from_alias("IBM-1140//TRANSLIT"),
        Some(CodepageId::Ibm1140)
    );
    assert_eq!(CodepageId::from_alias("ebcdic"), Some(CodepageId::Ibm037));
    assert_eq!(
        CodepageId::from_alias("latin9"),
        Some(CodepageId::Iso8859_15)
    );
    assert_eq!(
        CodepageId::from_alias("cp932"),
        Some(CodepageId::ShiftJisCp932)
    );
    assert_eq!(CodepageId::from_alias("gbk"), Some(CodepageId::Gb18030));
    assert_eq!(
        CodepageId::from_alias("ANSI_X3.4-1968"),
        Some(CodepageId::Ascii)
    );
    assert_eq!(CodepageId::from_ccsid(999_999), None);
    assert_eq!(CodepageId::from_alias("unknown-charset"), None);

    let mut sans = SanitizerSet::default();
    assert!(sans.is_empty());
    assert!(!sans.apply_cli_flag("-O2")?);
    assert!(sans.apply_cli_flag("-fsanitize=address,undefined")?);
    assert!(!sans.is_empty());
    assert!(sans.contains(SanitizerKind::Address));
    assert!(sans.contains(SanitizerKind::Undefined));
    assert!(sans.apply_cli_flag("-fno-sanitize=address")?);
    assert!(!sans.contains(SanitizerKind::Address));
    assert!(sans.contains(SanitizerKind::Undefined));
    assert!(sans.apply_cli_flag("-fno-sanitize=all")?);
    assert!(sans.is_empty());
    assert!(sans.apply_cli_flag("-fsanitize=").is_err());
    assert!(sans.apply_cli_flag("-fsanitize=all").is_err());
    assert!(sans.apply_cli_flag("-fsanitize=thread").is_err());

    assert_eq!(WalGeneration::INITIAL.get(), 1);
    assert_eq!(WalGeneration::try_new(42)?.get(), 42);
    assert_eq!(WalGeneration::INITIAL.next_checked()?.get(), 2);
    assert!(WalGeneration::try_new(0).is_err());
    assert!(WalGeneration::try_new(u64::MAX)?.next_checked().is_err());

    let slot_a = RecordLockSlotOffset::from_key_bytes(b"CUST-0001");
    let slot_b = RecordLockSlotOffset::from_relative_slot(17);
    assert_eq!(RecordLockSlotOffset::try_new(slot_a.get())?, slot_a);
    assert!(slot_a.as_posix_off_t() >= 0x4000_0000_0000_0000);
    assert_ne!(slot_a, slot_b);
    assert!(RecordLockSlotOffset::try_new(0).is_err());
    assert!(RecordLockSlotOffset::try_new(u64::MAX).is_err());

    assert_eq!(CleanPagePoolCapacity::DEFAULT_COMPACT.get(), 64);
    assert_eq!(
        CleanPagePoolCapacity::DEFAULT_MASS_UPDATE.max_bytes(),
        256 * 4096
    );
    assert_eq!(CleanPagePoolCapacity::try_new(128)?.get(), 128);
    assert!(CleanPagePoolCapacity::try_new(8).is_err());
    assert!(CleanPagePoolCapacity::try_new(20_000).is_err());

    assert_eq!(DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2.get(), 19);
    assert_eq!(DecimalOutlineDigitThreshold::DEFAULT_INLINED_O3.get(), 38);
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O0),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O1),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O2),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::Os),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::Oz),
        DecimalOutlineDigitThreshold::DEFAULT_OUTLINED_O2
    );
    assert_eq!(
        DecimalOutlineDigitThreshold::default_for_opt_level(OptimizationLevel::O3),
        DecimalOutlineDigitThreshold::DEFAULT_INLINED_O3
    );
    assert_eq!(DecimalOutlineDigitThreshold::try_new(25)?.get(), 25);
    assert!(DecimalOutlineDigitThreshold::try_new(0).is_err());
    assert!(DecimalOutlineDigitThreshold::try_new(39).is_err());
    Ok(())
}

/// Verifies `SsrangeMode::default()` and `SsrangeMode::parse_directive_option` across levels `1..=3` and invalid inputs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ssrange_mode_directive_parsing() {
    assert_eq!(
        coblang_common::SsrangeMode::default(),
        coblang_common::SsrangeMode::Off
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option(" 1 "),
        Some(coblang_common::SsrangeMode::Level1)
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option("2"),
        Some(coblang_common::SsrangeMode::Level2)
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option("3"),
        Some(coblang_common::SsrangeMode::Level3)
    );
    assert_eq!(
        coblang_common::SsrangeMode::parse_directive_option("0"),
        None
    );
}

/// Verifies `PointerByteWidth::from_usize_byte_width` and `TargetEndianness::from_target_triple` across 32-bit, 64-bit, big-endian, and little-endian triples.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pointer_byte_width_and_target_endianness_helpers() {
    assert_eq!(
        PointerByteWidth::from_usize_byte_width(4),
        PointerByteWidth::Bytes4
    );
    assert_eq!(
        PointerByteWidth::from_usize_byte_width(8),
        PointerByteWidth::Bytes8
    );
    assert_eq!(
        PointerByteWidth::default(),
        PointerByteWidth::from_usize_byte_width(size_of::<usize>())
    );
    assert_eq!(
        TargetEndianness::from_target_triple("s390x-unknown-linux-gnu"),
        TargetEndianness::Big
    );
    assert_eq!(
        TargetEndianness::from_target_triple("powerpc64-unknown-linux-gnu"),
        TargetEndianness::Big
    );
    assert_eq!(
        TargetEndianness::from_target_triple("powerpc64le-unknown-linux-gnu"),
        TargetEndianness::Little
    );
}
