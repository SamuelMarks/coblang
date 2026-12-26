//! Exhaustive variant and payload unit tests.

#![deny(clippy::indexing_slicing)]

use std::error::Error as _;
use std::path::PathBuf;

use super::CoblangError;
use crate::bounds::{FileStatusKind, ResourceLimitKind};
use crate::domain::{
    BenchmarkRegressionMetric, BenchmarkToolRole, DebugInfoFormat, DecimalOpKind,
    ExecStatementKind, FeatureTag, HirConstructKind, LtoMode, LtoPipelineStage, MarkupFormatKind,
    MlirBuildConstruct, MlirVerifyStage, MsvcCrtLinkage, MsvcDiscoveryComponent, TextEncoding,
    WasmComponentStage, WasmTargetTripleKind, WitConstructKind,
};
use crate::error_context::{ProcessExitStatus, SourceLocus, TargetTriple};
use crate::span::{ColumnNumber, LineNumber, ResolvedLocation};

/// Verifies that `rendered` is non-empty without triggering `clippy::non_empty_string_check`.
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
            source_file: PathBuf::from("run.at"),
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
            path: PathBuf::from("default.conf"),
            line: ln1,
            message: String::from("bad key"),
        },
        CoblangError::EncodingConversion {
            encoding: TextEncoding::Ascii,
            byte_offset: 0,
            message: String::from("non-ascii"),
        },
        CoblangError::PreprocessError {
            file: PathBuf::from("p.cob"),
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
            location: SourceLocus::new("p.cob", ln1, col1),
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
            triple: TargetTriple::from("bad-triple"),
            message: String::from("unknown target"),
        },
        CoblangError::LinkerInvocation {
            linker_bin: PathBuf::from("cc"),
            exit_code: ProcessExitStatus::Code(1),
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
            path: PathBuf::from("f.isam"),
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
            location: SourceLocus::synthetic("i.cob"),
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
            path: PathBuf::from("BENCHMARKS.md"),
            message: String::from("no markers"),
        },
        CoblangError::LlvmPassBuilderFailure {
            pipeline: String::from("default<O2>"),
            triple: TargetTriple::from(String::from("x86_64-unknown-linux-gnu")),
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
            library_path: PathBuf::from("mlir.lib"),
        },
        CoblangError::DebugInfoEmission {
            format: DebugInfoFormat::DwarfV4,
            target_triple: TargetTriple::new("x86_64-unknown-linux-gnu"),
            message: String::from("bad scope"),
        },
        CoblangError::LtoPipeline {
            mode: LtoMode::Thin,
            stage: LtoPipelineStage::PreLinkPasses,
            message: String::from("lto err"),
        },
        CoblangError::BenchmarkReportSchema {
            path: PathBuf::from("r.json"),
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
            triple: WasmTargetTripleKind::Wasm32Wasip1,
            searched_paths: String::from("target/wasm-sysroot"),
            reason: String::from("missing archive"),
        },
        CoblangError::WasmBinaryValidation {
            path: PathBuf::from("a.wasm"),
            offset: 0,
            message: String::from("bad magic"),
        },
        CoblangError::WasmAbiSignatureMismatch {
            symbol: String::from("cob_move"),
            expected_sig: String::from("(i32, i32)"),
            found_sig: String::from("(i64, i32)"),
        },
        CoblangError::WasmOptimizerInvocation {
            tool_bin: PathBuf::from("wasm-opt"),
            exit_code: ProcessExitStatus::from(Some(1)),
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
            runtime_bin: PathBuf::from("wasmtime"),
            module_path: PathBuf::from("a.wasm"),
            exit_code: ProcessExitStatus::from(None),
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
    let resolved = ResolvedLocation {
        file_path: String::from("c.cob"),
        line: ln1,
        column: ColumnNumber::ONE,
    };
    vec![
        CoblangError::IsamWalJournal {
            path: PathBuf::from("f.wal"),
            frame_index: 1,
            reason: String::from("bad crc"),
        },
        CoblangError::OsRecordLock {
            path: PathBuf::from("f.dat"),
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
            path: PathBuf::from("/etc/terminfo"),
            reason: String::from("short"),
        },
        CoblangError::ExecPreprocess {
            kind: ExecStatementKind::Cics,
            location: SourceLocus::from(&resolved),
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

/// Instantiates every variant of [`CoblangError`] and [`crate::error_context`] types, verifying `Display`, `Debug`, and `Error::source()`.
///
/// # Panics
///
/// Panics if any variant renders empty text or reports an unexpected `Error::source()`.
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

    let wasm_triple = TargetTriple::from(WasmTargetTripleKind::Wasm32Wasip2);
    assert_eq!(wasm_triple.as_str(), "wasm32-wasip2");
    assert_eq!(wasm_triple.to_string(), "wasm32-wasip2");
    assert_eq!(ProcessExitStatus::from_option(None).code(), None);
    assert_eq!(
        ProcessExitStatus::from_option(None).to_string(),
        "unavailable"
    );
    assert_eq!(ProcessExitStatus::from_option(Some(7)).code(), Some(7));
    assert_eq!(ProcessExitStatus::from_option(Some(7)).to_string(), "7");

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
