//! Manifest bundle encoder/decoder round-trip and malformed-record rejection tests.

use coblang_common::{
    Capability, CompilationMode, CompileCSpec, CompileCobolSpec, DiagnosticSeverity, Dialect,
    ExpectedDiagnostic, FeatureTag, OptimizationLevel, OutputMatcher, Provenance, Result,
    RunBinarySpec, SourceFormat, SuiteId, TestManifest, TestStep, TextEncoding, WorkspaceFile,
    decode_manifest_bundle, encode_manifest_bundle, hex_decode, hex_decode_utf8, hex_encode,
};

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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn manifest_decoder_rejects_malformed_records() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
