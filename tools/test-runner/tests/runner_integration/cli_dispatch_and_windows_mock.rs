//! Ratchet policies, CLI subcommands, benchmark dispatch, Windows MSVC helpers, and cache tests.

use super::canary_prov_and_subprocesses::base_cobol_spec;
#[cfg(not(windows))]
use super::canary_prov_and_subprocesses::mark_exec_permissions;
use super::driver_cli_and_bundle_writer::simple_canary;
use coblang_common::{
    CompilationMode, CompileCSpec, DriverFlavor, FeatureTag, OutputMatcher, Result, RunBinarySpec,
    SuiteId, TestManifest, TestOutcome, TestStep, encode_manifest_bundle,
};
use coblang_test_runner::capabilities::HostCapabilities;
use coblang_test_runner::cli::{RunnerCommand, parse_runner_cli, resolve_oracle_backend, run_cli};
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, TestExecutionRecord, execute_single_test,
};
use coblang_test_runner::matcher::DiagnosticMessagePolicy;
use coblang_test_runner::ratchet::{
    CompletenessPolicy, NonPassTolerance, OutcomeCounts, RatchetPolicy, decode_expectations,
    emit_lit_wrappers, encode_expectations, render_summary_json, render_summary_markdown,
    snapshot_expectations, verify_ratchet, verify_ratchet_with_policy,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Tests `ratchet.rs`, `cli.rs`, `emit_lit_wrappers`, and the `coblang-test` binary.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ratchet_cli_lit_and_binary_coverage() -> Result<()> {
    let mut counts = OutcomeCounts::default();
    for o in [
        TestOutcome::Pass,
        TestOutcome::XFail,
        TestOutcome::Fail,
        TestOutcome::XPass,
        TestOutcome::Skip,
    ] {
        counts.record(o);
    }
    assert_eq!(counts.total, 5);

    let recs = vec![
        TestExecutionRecord {
            id: String::from("t/pass"),
            suite: SuiteId::Canary,
            outcome: TestOutcome::Pass,
            detail: String::new(),
            feature_tags: vec![FeatureTag::StageParseSema],
        },
        TestExecutionRecord {
            id: String::from("t/xfail"),
            suite: SuiteId::Gcobol,
            outcome: TestOutcome::XFail,
            detail: String::from("unimpl"),
            feature_tags: vec![FeatureTag::FeatureArith],
        },
        TestExecutionRecord {
            id: String::from("t/skip"),
            suite: SuiteId::GnuCobol,
            outcome: TestOutcome::Skip,
            detail: String::from("skipped"),
            feature_tags: Vec::new(),
        },
    ];
    let snap = snapshot_expectations(&recs);
    let encoded = encode_expectations(&snap);
    let decoded = decode_expectations(&format!("{encoded}\u{000a}"))?;
    assert_eq!(decoded, snap);
    assert!(decode_expectations("malformed_only_one_col").is_err());
    assert!(decode_expectations("id\u{0009}BAD\u{0009}note").is_err());

    verify_ratchet(&recs, Some(&snap))?;
    verify_ratchet_policy_and_drift_matrix(&recs, &snap)?;

    let md = render_summary_markdown(&recs);
    assert!(md.contains("`canary`"));
    assert!(md.contains("`feature:arith`"));
    let js = render_summary_json(&recs);
    assert!(js.contains(r#""canary":{"total":1"#));

    exercise_cli_parser_errors()?;
    exercise_cli_dispatch_and_binary()
}

/// Exercises [`NonPassTolerance`], [`CompletenessPolicy`], status drift, and regression branches.
///
/// # Arguments
///
/// * `recs` - Baseline test execution records.
/// * `snap` - Baseline expectation snapshot map.
///
/// # Errors
///
/// Propagates unexpected ratchet failures on valid subsets.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_ratchet_policy_and_drift_matrix(
    recs: &[TestExecutionRecord],
    snap: &BTreeMap<String, coblang_test_runner::ratchet::ExpectationEntry>,
) -> Result<()> {
    verify_ratchet_with_policy(
        recs.get(..1).unwrap_or(&[]),
        Some(snap),
        RatchetPolicy {
            completeness: CompletenessPolicy::FilteredSubsetAllowed,
            tolerance: NonPassTolerance::RequireAllPass,
        },
    )?;

    assert_eq!(
        NonPassTolerance::BaselineAllowed.with_forbid_xfail(),
        NonPassTolerance::ForbidXFail
    );
    assert_eq!(
        NonPassTolerance::ForbidXFail.with_forbid_xfail(),
        NonPassTolerance::ForbidXFail
    );
    assert_eq!(
        NonPassTolerance::ForbidSkip.with_forbid_xfail(),
        NonPassTolerance::RequireAllPass
    );
    assert_eq!(
        NonPassTolerance::BaselineAllowed.with_forbid_skip(),
        NonPassTolerance::ForbidSkip
    );
    assert_eq!(
        NonPassTolerance::ForbidSkip.with_forbid_skip(),
        NonPassTolerance::ForbidSkip
    );
    assert_eq!(
        NonPassTolerance::ForbidXFail.with_forbid_skip(),
        NonPassTolerance::RequireAllPass
    );

    let mut with_untracked = recs.to_vec();
    with_untracked.push(TestExecutionRecord {
        id: String::from("t/brand_new"),
        suite: SuiteId::Canary,
        outcome: TestOutcome::Pass,
        detail: String::new(),
        feature_tags: Vec::new(),
    });
    assert!(
        verify_ratchet(&with_untracked, Some(snap))
            .err()
            .is_some_and(|e| e.to_string().contains("UNTRACKED TEST t/brand_new"))
    );
    assert!(
        verify_ratchet(recs.get(..2).unwrap_or(&[]), Some(snap))
            .err()
            .is_some_and(|e| e.to_string().contains("MISSING EXECUTION t/skip"))
    );
    assert!(
        verify_ratchet_with_policy(
            recs,
            Some(snap),
            RatchetPolicy {
                completeness: CompletenessPolicy::ExactSetParity,
                tolerance: NonPassTolerance::ForbidXFail,
            },
        )
        .err()
        .is_some_and(|e| e.to_string().contains("FORBIDDEN XFAIL t/xfail"))
    );
    assert!(
        verify_ratchet_with_policy(
            recs,
            Some(snap),
            RatchetPolicy {
                completeness: CompletenessPolicy::ExactSetParity,
                tolerance: NonPassTolerance::ForbidSkip,
            },
        )
        .err()
        .is_some_and(|e| e.to_string().contains("FORBIDDEN SKIP t/skip"))
    );
    verify_ratchet_single_record_violations(snap);
    Ok(())
}

/// Asserts every single-record violation message produced by [`verify_ratchet_with_policy`].
///
/// # Arguments
///
/// * `snap` - Baseline expectation snapshot map.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_ratchet_single_record_violations(
    snap: &BTreeMap<String, coblang_test_runner::ratchet::ExpectationEntry>,
) {
    for (id, suite, outcome, expected_snippet) in [
        (
            "t/fail",
            SuiteId::Canary,
            TestOutcome::Fail,
            "FAIL t/fail: delta",
        ),
        (
            "t/xpass",
            SuiteId::Canary,
            TestOutcome::XPass,
            "XPASS t/xpass: delta",
        ),
        (
            "t/pass",
            SuiteId::Canary,
            TestOutcome::XFail,
            "REGRESSION t/pass: baseline PASS became XFAIL (delta)",
        ),
        (
            "t/pass",
            SuiteId::Canary,
            TestOutcome::Skip,
            "REGRESSION t/pass: baseline PASS became SKIP (delta)",
        ),
        (
            "t/xfail",
            SuiteId::Gcobol,
            TestOutcome::Pass,
            "UNRECORDED PROGRESSION t/xfail: baseline XFAIL became PASS",
        ),
        (
            "t/skip",
            SuiteId::GnuCobol,
            TestOutcome::Pass,
            "UNRECORDED PROGRESSION t/skip: baseline SKIP became PASS",
        ),
        (
            "t/xfail",
            SuiteId::Gcobol,
            TestOutcome::Skip,
            "STATUS DRIFT t/xfail: baseline XFAIL became SKIP (delta)",
        ),
        (
            "t/skip",
            SuiteId::GnuCobol,
            TestOutcome::XFail,
            "STATUS DRIFT t/skip: baseline SKIP became XFAIL (delta)",
        ),
    ] {
        let bad = TestExecutionRecord {
            id: String::from(id),
            suite,
            outcome,
            detail: String::from("delta"),
            feature_tags: Vec::new(),
        };
        let err_msg = verify_ratchet_with_policy(
            &[bad],
            Some(snap),
            RatchetPolicy {
                completeness: CompletenessPolicy::FilteredSubsetAllowed,
                tolerance: NonPassTolerance::BaselineAllowed,
            },
        )
        .err()
        .map_or_else(String::new, |e| e.to_string());
        assert!(
            err_msg.contains(expected_snippet),
            "expected `{expected_snippet}` in `{err_msg}`"
        );
    }
}

/// Exercises invalid option combinations in `parse_runner_cli` and `resolve_oracle_backend`.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_cli_parser_errors() -> Result<()> {
    let s = |xs: &[&str]| -> Vec<String> { xs.iter().map(|x| String::from(*x)).collect() };
    assert_eq!(parse_runner_cli(&s(&["--help"]))?, RunnerCommand::Help);
    assert!(matches!(
        resolve_oracle_backend(Some("cobc"))?,
        CompilerBackend::External { .. }
    ));
    assert!(matches!(
        resolve_oracle_backend(Some("gcobol"))?,
        CompilerBackend::External { .. }
    ));
    assert!(resolve_oracle_backend(Some("bad")).is_err());

    for invalid in [
        &[][..],
        &["nope"][..],
        &["run"][..],
        &["run", "--bundle"][..],
        &["run", "--bundle-dir"][..],
        &["run", "--baseline"][..],
        &["run", "--write-baseline"][..],
        &["run", "--oracle"][..],
        &["run", "--filter"][..],
        &["run", "--tag"][..],
        &["run", "--tag", "bad:tag", "--bundle", "a"][..],
        &["run", "--jobs"][..],
        &["run", "--jobs", "x", "--bundle", "a"][..],
        &["run", "--bad"][..],
        &["run-one"][..],
        &["run-one", "--bundle"][..],
        &["run-one", "--bundle", "a", "--id"][..],
        &["run-one", "--bundle", "a", "--bad"][..],
        &["summary"][..],
        &["summary", "--bundle"][..],
        &["summary", "--bundle-dir"][..],
        &["summary", "--output"][..],
        &["summary", "--json"][..],
        &["summary", "--filter"][..],
        &["summary", "--tag"][..],
        &["summary", "--tag", "bad:tag", "--bundle", "a"][..],
        &["summary", "--jobs"][..],
        &["summary", "--jobs", "x", "--bundle", "a"][..],
        &["summary", "--bad"][..],
        &["emit-lit"][..],
        &["emit-lit", "--bundle"][..],
        &["emit-lit", "--bundle", "a", "--out-dir"][..],
        &["emit-lit", "--bad"][..],
    ] {
        assert!(parse_runner_cli(&s(invalid)).is_err());
    }
    Ok(())
}

/// Writes a 2-manifest fixture bundle inside `tmp` for CLI subcommand testing.
///
/// # Arguments
///
/// * `tmp` - Test `&Path` tmp argument.
///
/// # Errors
///
/// Returns `Err(Vec<TestManifest>))` when validation, decoding, or execution fails.
fn build_cli_fixture_bundle(tmp: &Path) -> Result<(PathBuf, Vec<TestManifest>)> {
    let bundle = tmp.join("b.bundle");
    let mut skip_m = simple_canary("flat_skip", "OK", Some("xf"), Vec::new(), None, Vec::new());
    skip_m.skip_reason = Some(String::from("sk"));
    let mut tagged = simple_canary(
        "sub/t1",
        "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. T1.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "a.o",
        ))],
    );
    tagged.feature_tags = vec![FeatureTag::StageParseSema];
    let mut untagged = simple_canary(
        "sub/t2",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "b.o",
        ))],
    );
    untagged.feature_tags = vec![FeatureTag::FeatureArith];
    let manifests = vec![tagged, untagged, skip_m];
    std::fs::write(&bundle, encode_manifest_bundle(&manifests))?;
    Ok((bundle, manifests))
}

/// Exercises `run_cli` subcommands (`run`, `run-one`, `summary`, `emit-lit`) and `CARGO_BIN_EXE_coblang-test`.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all`, `build_cli_fixture_bundle` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_cli_dispatch_and_binary() -> Result<()> {
    let s = |xs: &[&str]| -> Vec<String> { xs.iter().map(|x| String::from(*x)).collect() };
    let tmp = std::env::temp_dir().join(format!("coblang-cli-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let (bundle, manifests) = build_cli_fixture_bundle(&tmp)?;

    let base_file = tmp.join("base.exp");
    let sum_file = tmp.join("sum.md");
    let json_file = tmp.join("sum.json");
    let lit_dir = tmp.join("lit");
    std::fs::create_dir_all(&lit_dir)?;
    std::fs::write(tmp.join("notes.txt"), "non-bundle\u{000a}")?;
    let tmp_str = tmp.to_string_lossy().to_string();
    let b_str = bundle.to_string_lossy().to_string();
    let base_str = base_file.to_string_lossy().to_string();
    let sum_str = sum_file.to_string_lossy().to_string();
    let json_str = json_file.to_string_lossy().to_string();
    let lit_str = lit_dir.to_string_lossy().to_string();

    let mut out = Vec::new();
    let mut err = Vec::new();
    let cases: &[(&[&str], u8)] = &[
        (&["help"], 0),
        (&[], 2),
        (
            &[
                "run",
                "--bundle-dir",
                &tmp_str,
                "--write-baseline",
                &base_str,
                "-j",
                "2",
            ],
            0,
        ),
        (
            &[
                "run",
                "--bundle",
                &b_str,
                "--baseline",
                &base_str,
                "--ratchet",
            ],
            0,
        ),
        (&["run", "--bundle", &b_str, "--ratchet"], 0),
        (&["run", "--bundle", &b_str, "--oracle", "bad"], 1),
        (&["run-one", "--bundle", &b_str, "--id", "sub/t1"], 0),
        (&["run-one", "--bundle", &b_str, "--id", "missing"], 1),
        (
            &[
                "summary",
                "--bundle-dir",
                &tmp_str,
                "--output",
                &sum_str,
                "--json",
                &json_str,
                "--write-baseline",
                &base_str,
                "-j",
                "2",
            ],
            0,
        ),
        (
            &[
                "summary",
                "--bundle",
                &b_str,
                "--filter",
                "sub/",
                "--tag",
                "stage:parse-sema",
            ],
            0,
        ),
        (&["emit-lit", "--bundle", &b_str, "--out-dir", &lit_str], 0),
    ];
    for (raw, code) in cases {
        assert_eq!(run_cli(&s(raw), &tmp, &mut out, &mut err), *code);
    }
    verify_cli_zero_tolerance_run_cases(&b_str, &base_str, &tmp);
    assert_eq!(emit_lit_wrappers(&manifests, &bundle, &lit_dir)?, 3);
    assert!(
        Command::new(env!("CARGO_BIN_EXE_coblang-test"))
            .arg("--help")
            .output()?
            .status
            .success()
    );
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `run_cli` with `--require-zero-xfail`, `--require-zero-skip`, and `--require-all-pass`.
///
/// # Arguments
///
/// * `b_str` - Path string to the fixture `.bundle`.
/// * `base_str` - Path string to the fixture baseline file.
/// * `tmp` - Scratch working directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_cli_zero_tolerance_run_cases(b_str: &str, base_str: &str, tmp: &Path) {
    let s = |xs: &[&str]| -> Vec<String> { xs.iter().map(|x| String::from(*x)).collect() };
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_cli(
            &s(&[
                "run",
                "--bundle",
                b_str,
                "--baseline",
                base_str,
                "--filter",
                "sub/",
                "--tag",
                "stage:parse-sema",
                "--require-zero-xfail",
                "--require-zero-skip",
            ]),
            tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    assert_eq!(
        run_cli(
            &s(&["run", "--bundle", b_str, "--require-all-pass"]),
            tmp,
            &mut out,
            &mut err,
        ),
        1
    );
}

/// Compiles a small C mock source into `<dir>/<stem>.exe` via `cl.exe` on Windows MSVC.
///
/// # Arguments
///
/// * `dir` - Temporary working directory.
/// * `stem` - Executable filename stem without extension.
/// * `c_source` - ANSI C source code.
///
/// # Errors
///
/// Returns `CoblangError` if writing `c_source` or spawning `cl.exe` fails.
///
/// # Panics
///
/// Panics if `cl.exe` exits with a non-zero status code.
#[cfg(windows)]
fn compile_windows_mock_exe(dir: &Path, stem: &str, c_source: &str) -> Result<PathBuf> {
    let c_path = dir.join(format!("{stem}.c"));
    let exe_path = dir.join(format!("{stem}.exe"));
    std::fs::write(&c_path, c_source)?;
    let status = Command::new("cl.exe")
        .current_dir(dir)
        .args(["/nologo", "/MD"])
        .arg(&c_path)
        .arg(format!("/Fe:{}", exe_path.display()))
        .status()?;
    assert!(status.success());
    Ok(exe_path)
}

/// Writes mock `fake_compiler` and `fake_hyperfine` executables inside `tmp` for `coblang-test benchmark`.
///
/// # Arguments
///
/// * `tmp` - Temporary directory.
///
/// # Errors
///
/// Returns `Err(PathBuf))` when validation, decoding, or execution fails.
fn write_mock_bench_subcommand_tools(tmp: &Path) -> Result<(PathBuf, PathBuf)> {
    #[cfg(not(windows))]
    {
        let fc = tmp.join("fake_compiler.sh");
        std::fs::write(
            &fc,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'fake 1.0.0'; exit 0; fi\nout=''\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"-o\" ]; then shift; out=\"$1\"; fi; shift; done\nprintf '#!/bin/sh\\necho OK\\n' > \"$out\"\nchmod +x \"$out\"\n",
        )?;
        mark_exec_permissions(&fc)?;

        let fh = tmp.join("fake_hyperfine.sh");
        std::fs::write(
            &fh,
            "#!/bin/sh\njf=''\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"--export-json\" ]; then shift; jf=\"$1\"; fi; shift; done\nprintf '{\"results\":[{\"median\":0.005,\"stddev\":0.001,\"memory_bytes\":1048576}]}' > \"$jf\"\n",
        )?;
        mark_exec_permissions(&fh)?;
        Ok((fc, fh))
    }
    #[cfg(windows)]
    {
        let stub_exe = compile_windows_mock_exe(
            tmp,
            "bench_stub",
            "#include <stdio.h>\nint main(void) { puts(\"OK\"); return 0; }\n",
        )?;
        let stub_posix = stub_exe.to_string_lossy().replace('\\', "/");
        let fake_compiler_exe = compile_windows_mock_exe(
            tmp,
            "fake_compiler",
            &format!(
                "#include <stdio.h>\n\
                 #include <string.h>\n\
                 int main(int argc, char **argv) {{\n\
                     char *out_path = NULL;\n\
                     int i;\n\
                     for (i = 1; i < argc; ++i) {{\n\
                         if (strcmp(argv[i], \"--version\") == 0) {{ puts(\"fake 1.0.0\"); return 0; }}\n\
                         if (strcmp(argv[i], \"-o\") == 0 && i + 1 < argc) {{ out_path = argv[++i]; }}\n\
                     }}\n\
                     if (out_path != NULL) {{\n\
                         FILE *src = fopen(\"{stub_posix}\", \"rb\");\n\
                         FILE *dst = fopen(out_path, \"wb\");\n\
                         char buf[4096];\n\
                         size_t n;\n\
                         if (src == NULL || dst == NULL) return 1;\n\
                         while ((n = fread(buf, 1, sizeof(buf), src)) > 0) {{ fwrite(buf, 1, n, dst); }}\n\
                         fclose(src);\n\
                         fclose(dst);\n\
                     }}\n\
                     return 0;\n\
                 }}\n"
            ),
        )?;
        let fake_hyperfine_exe = compile_windows_mock_exe(
            tmp,
            "fake_hyperfine",
            "#include <stdio.h>\n\
             #include <string.h>\n\
             int main(int argc, char **argv) {\n\
                 char *jf = NULL;\n\
                 int i;\n\
                 for (i = 1; i + 1 < argc; ++i) {\n\
                     if (strcmp(argv[i], \"--export-json\") == 0) { jf = argv[++i]; }\n\
                 }\n\
                 if (jf != NULL) {\n\
                     FILE *f = fopen(jf, \"wb\");\n\
                     if (f == NULL) return 1;\n\
                     fputs(\"{\\\"results\\\":[{\\\"median\\\":0.005,\\\"stddev\\\":0.001,\\\"memory_bytes\\\":1048576}]}\\n\", f);\n\
                     fclose(f);\n\
                 }\n\
                 return 0;\n\
             }\n",
        )?;
        Ok((fake_compiler_exe, fake_hyperfine_exe))
    }
}

/// Exercises `coblang-test benchmark` (`Help`, CLI error, execution error, and mock `PrintOnly` run).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn coblang_test_benchmark_subcommand_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang_test_bench_sub_{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("suite"))?;
    std::fs::write(tmp.join("suite/bench_01.cob"), "IDENTIFICATION DIVISION.\n")?;
    let (fake_compiler, fake_hf) = write_mock_bench_subcommand_tools(&tmp)?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        run_cli(
            &[String::from("benchmark"), String::from("--help")],
            &tmp,
            &mut out,
            &mut err,
        ),
        0
    );
    assert_eq!(
        run_cli(
            &[String::from("benchmark"), String::from("--unknown")],
            &tmp,
            &mut out,
            &mut err,
        ),
        2
    );
    assert_eq!(
        run_cli(
            &[
                String::from("benchmark"),
                String::from("--markdown-out"),
                tmp.join("missing.md").display().to_string(),
            ],
            &tmp,
            &mut out,
            &mut err,
        ),
        1
    );

    out.clear();
    let ok_args = vec![
        String::from("benchmark"),
        String::from("--suite-dir"),
        tmp.join("suite").display().to_string(),
        String::from("--work-dir"),
        tmp.join("work").display().to_string(),
        String::from("--coblang-bin"),
        fake_compiler.display().to_string(),
        String::from("--cobc-bin"),
        fake_compiler.display().to_string(),
        String::from("--gcobol-mode"),
        String::from("disabled"),
        String::from("--hyperfine-bin"),
        fake_hf.display().to_string(),
        String::from("--json-out"),
        tmp.join("rep.json").display().to_string(),
        String::from("--update-mode"),
        String::from("print-only"),
        String::from("--warmup"),
        String::from("0"),
        String::from("--runs"),
        String::from("1"),
    ];
    assert_eq!(run_cli(&ok_args, &tmp, &mut out, &mut err), 0);
    assert!(String::from_utf8_lossy(&out).contains("coblang-test benchmark: completed 1 workload"));

    out.clear();
    let merge_ok = vec![
        String::from("benchmark"),
        String::from("merge-reports"),
        String::from("--report"),
        tmp.join("rep.json").display().to_string(),
    ];
    assert_eq!(run_cli(&merge_ok, &tmp, &mut out, &mut err), 0);
    assert!(
        String::from_utf8_lossy(&out).contains("coblang-test benchmark: merged 1 platform report")
    );

    let merge_err = vec![
        String::from("benchmark"),
        String::from("merge-reports"),
        String::from("--report"),
        tmp.join("absent.json").display().to_string(),
    ];
    assert_eq!(run_cli(&merge_err, &tmp, &mut out, &mut err), 1);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises Windows MSVC NTSTATUS crash classification and `cl.exe` / `clang-cl.exe` companion C argument generation.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn windows_msvc_crash_and_c_companion_helpers() -> Result<()> {
    use coblang_common::{CCompilerFlavor, TargetOsFamily};
    use coblang_test_runner::process::{
        build_c_companion_args, classify_process_crash_signal, detect_test_c_compiler_flavor,
    };

    assert_eq!(classify_process_crash_signal(Some(0), Some(9)), Some(9));
    assert_eq!(classify_process_crash_signal(None, None), None);
    assert_eq!(classify_process_crash_signal(Some(0), None), None);
    for (nt, sig) in [
        (0xC000_0005_u32, 11),
        (0xC000_00FD_u32, 11),
        (0xC000_0409_u32, 6),
        (0xC000_0135_u32, 6),
        (0xC000_001D_u32, 4),
        (0xC000_0094_u32, 8),
    ] {
        assert_eq!(
            classify_process_crash_signal(Some(i32::from_ne_bytes(nt.to_ne_bytes())), None),
            Some(sig)
        );
    }

    assert_eq!(
        detect_test_c_compiler_flavor(Path::new("C:\\VC\\cl.exe")),
        CCompilerFlavor::MsvcCl
    );
    assert_eq!(
        detect_test_c_compiler_flavor(Path::new("clang-cl.exe")),
        CCompilerFlavor::ClangCl
    );
    assert_eq!(
        detect_test_c_compiler_flavor(Path::new("clang")),
        CCompilerFlavor::PosixCc
    );
    assert_eq!(
        detect_test_c_compiler_flavor(Path::new("")),
        CCompilerFlavor::PosixCc
    );

    let dll_spec = CompileCSpec {
        sources: vec![String::from("helper.c")],
        shared: true,
        output: String::from("helper.dll"),
    };
    let obj_spec = CompileCSpec {
        sources: vec![String::from("helper.c")],
        shared: false,
        output: String::from("helper.obj"),
    };
    let cl_dll = build_c_companion_args(
        &dll_spec,
        CCompilerFlavor::MsvcCl,
        Path::new("C:\\inc"),
        Some(Path::new("C:\\rt")),
        &[String::from("helper_fn")],
        TargetOsFamily::Windows,
    );
    assert!(
        cl_dll.iter().any(|a| a == "/LD")
            && cl_dll.iter().any(|a| a == "coblang_rt.dll.lib")
            && cl_dll.iter().any(|a| a == "/EXPORT:helper_fn")
    );
    let cl_dll_export_only = build_c_companion_args(
        &dll_spec,
        CCompilerFlavor::MsvcCl,
        Path::new("C:\\inc"),
        None,
        &[String::from("helper_fn")],
        TargetOsFamily::Windows,
    );
    assert!(
        cl_dll_export_only.iter().any(|a| a == "/link")
            && cl_dll_export_only.iter().any(|a| a == "/EXPORT:helper_fn")
    );
    let cl_dll_no_rt = build_c_companion_args(
        &dll_spec,
        CCompilerFlavor::ClangCl,
        Path::new("C:\\inc"),
        None,
        &[],
        TargetOsFamily::Windows,
    );
    assert!(!cl_dll_no_rt.iter().any(|a| a == "/link"));
    let cl_obj = build_c_companion_args(
        &obj_spec,
        CCompilerFlavor::MsvcCl,
        Path::new("C:\\inc"),
        None,
        &[],
        TargetOsFamily::Windows,
    );
    assert!(cl_obj.iter().any(|a| a == "/c") && cl_obj.iter().any(|a| a == "/Fohelper.obj"));
    verify_posix_c_companion_args(&dll_spec, &obj_spec);
    core::hint::black_box(Ok(()))
}

/// Verifies `build_c_companion_args` for `PosixCc` across Linux, macOS, and object-only modes.
///
/// # Arguments
///
/// * `dll_spec` - Shared library [`CompileCSpec`].
/// * `obj_spec` - Object file [`CompileCSpec`].
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_posix_c_companion_args(dll_spec: &CompileCSpec, obj_spec: &CompileCSpec) {
    use coblang_common::{CCompilerFlavor, TargetOsFamily};
    use coblang_test_runner::process::build_c_companion_args;

    let cc_linux = build_c_companion_args(
        dll_spec,
        CCompilerFlavor::PosixCc,
        Path::new("/inc"),
        None,
        &[],
        TargetOsFamily::Linux,
    );
    assert!(!cc_linux.iter().any(|a| a.contains("dynamic_lookup")));
    let cc_macos = build_c_companion_args(
        dll_spec,
        CCompilerFlavor::PosixCc,
        Path::new("/inc"),
        None,
        &[],
        TargetOsFamily::MacOs,
    );
    assert!(cc_macos.iter().any(|a| a.contains("dynamic_lookup")));
    let cc_posix_obj = build_c_companion_args(
        obj_spec,
        CCompilerFlavor::PosixCc,
        Path::new("/inc"),
        None,
        &[],
        TargetOsFamily::Linux,
    );
    assert!(cc_posix_obj.iter().any(|a| a == "-c"));
}

/// Verifies `extract_c_top_level_function_names` across prototypes, function pointers, `DllMain`, and nested parens.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn extract_c_top_level_function_names_all_branches() -> Result<()> {
    let c_fns = coblang_test_runner::process::extract_c_top_level_function_names(
        "(anon);\nint proto(void);\nvoid (*fp)(void);\nint DllMain(void) { return 1; }\nint spaced (void) { return 0; }\nint real_fn_1(int (x)) { if (x) { return 1; } return 0; }\nint unclosed(",
    );
    assert_eq!(
        c_fns,
        vec![String::from("spaced"), String::from("real_fn_1")]
    );
    core::hint::black_box(Ok(()))
}

/// Exercises Windows POSIX shell discovery, DLL runtime staging, `.exe` shim lookup, and `.at` preamble/env generation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn windows_shell_driver_staging_and_env_helpers() -> Result<()> {
    use coblang_common::TargetOsFamily;
    use coblang_test_runner::shell_driver::{
        build_sandbox_env_for_os, build_shell_preamble_for_os, detect_runtime_lib_dir_from,
        resolve_embedded_shims_from, resolve_posix_shell_from, resolve_shim_exec_lines,
        stage_file_link_or_copy, stage_hardlink_or_copy, stage_runtime_aliases,
    };

    assert_eq!(
        resolve_posix_shell_from(Some("/custom/sh"), None, TargetOsFamily::Windows, &|p| {
            p == Path::new("/custom/sh")
        }),
        PathBuf::from("/custom/sh")
    );
    assert_eq!(
        resolve_posix_shell_from(Some(""), None, TargetOsFamily::Windows, &|p| {
            p == Path::new(r"C:\msys64\usr\bin\sh.exe")
        }),
        PathBuf::from(r"C:\msys64\usr\bin\sh.exe")
    );
    assert_eq!(
        resolve_posix_shell_from(
            Some("/missing"),
            Some(std::ffi::OsStr::new("/pbin")),
            TargetOsFamily::Windows,
            &|p| p == Path::new("/pbin").join("sh.exe"),
        ),
        Path::new("/pbin").join("sh.exe")
    );
    assert_eq!(
        resolve_posix_shell_from(
            None,
            Some(std::ffi::OsStr::new("/empty")),
            TargetOsFamily::Windows,
            &|_| false,
        ),
        PathBuf::from("sh.exe")
    );
    assert_eq!(
        resolve_posix_shell_from(None, None, TargetOsFamily::Windows, &|_| false),
        PathBuf::from("sh.exe")
    );

    let tmp = std::env::temp_dir().join(format!("coblang-win-tr-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let rt_dir = tmp.join("rt");
    let sb_dir = tmp.join("sb");
    std::fs::create_dir_all(&rt_dir)?;
    std::fs::create_dir_all(&sb_dir)?;
    std::fs::write(rt_dir.join("coblang_rt.dll"), b"MZ")?;
    stage_runtime_aliases(&rt_dir, &sb_dir);
    assert!(sb_dir.join("coblang_rt.dll").is_file() && sb_dir.join("libcob.dll").is_file());
    stage_hardlink_or_copy(&rt_dir.join("coblang_rt.dll"), &sb_dir.join("hl_copy.dll"));
    assert!(sb_dir.join("hl_copy.dll").is_file());
    stage_file_link_or_copy(&tmp.join("nonexistent_src"), &sb_dir.join("sub/fail"));
    stage_hardlink_or_copy(&tmp.join("nonexistent_src"), &sb_dir.join("sub/fail2"));
    assert_eq!(
        detect_runtime_lib_dir_from(None, Some(&rt_dir.join("bin/app.exe")), &tmp),
        Some(rt_dir.clone())
    );
    let rt2 = tmp.join("rt_imp");
    std::fs::create_dir_all(&rt2)?;
    std::fs::write(rt2.join("coblang_rt.dll.lib"), b"LIB")?;
    assert_eq!(
        detect_runtime_lib_dir_from(None, Some(&rt2.join("bin/app.exe")), &tmp),
        Some(rt2)
    );

    std::fs::write(rt_dir.join("cobc-shim.exe"), b"MZ")?;
    std::fs::write(rt_dir.join("cobcrun-shim.exe"), b"MZ")?;
    let (c_sh, r_sh) = resolve_shim_exec_lines(&CompilerBackend::CoblangCompiled {
        compiler_bin: rt_dir.join("coblang.exe"),
        cobcrun_bin: rt_dir.join("cobcrun-shim.exe"),
        compile_timeout_ms: 1000,
    });
    assert!(c_sh.contains("cobc-shim.exe") && r_sh.contains("cobcrun-shim.exe"));
    let (ec_sh, _) = resolve_embedded_shims_from(Some(&rt_dir.join("deps/t.exe")));
    assert!(ec_sh.contains("cobc-shim.exe"));

    let win_env_rt = build_sandbox_env_for_os(
        &sb_dir,
        Some(&rt_dir),
        "C:\\Windows",
        TargetOsFamily::Windows,
    );
    let win_env_no_rt =
        build_sandbox_env_for_os(&sb_dir, None, "C:\\Windows", TargetOsFamily::Windows);
    assert!(
        win_env_rt
            .iter()
            .any(|(k, v)| k == "COB_EXE_EXT" && v == ".exe")
    );
    assert!(
        win_env_no_rt
            .iter()
            .any(|(k, v)| k == "PATH" && v.contains(';'))
    );
    let win_pre = build_shell_preamble_for_os(Path::new("cl.exe"), TargetOsFamily::Windows);
    assert!(win_pre.contains("COB_ON_WINDOWS='yes'") && win_pre.contains("COB_EXE_EXT='.exe'"));
    verify_cross_os_shell_and_run_env_helpers(&sb_dir, &rt_dir);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies Linux `shell_driver` branches and `build_windows_run_env_from` `PATH` merging.
///
/// # Arguments
///
/// * `sb_dir` - Sandbox directory.
/// * `rt_dir` - Runtime library directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_cross_os_shell_and_run_env_helpers(sb_dir: &Path, rt_dir: &Path) {
    use coblang_common::{PointerByteWidth, TargetOsFamily};
    use coblang_test_runner::shell_driver::{
        append_windows_posix_shell_dir_to_path, build_sandbox_env_for_os,
        build_shell_preamble_for_os, build_shell_preamble_for_target, resolve_posix_shell_from,
    };

    assert_eq!(
        append_windows_posix_shell_dir_to_path(
            Path::new(r"C:\Program Files\Git\usr\bin\sh.exe"),
            "C:\\VC"
        ),
        r"C:\VC;C:\Program Files\Git\usr\bin"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(
            Path::new(r"C:\Program Files\Git\usr\bin\sh.exe"),
            ""
        ),
        r"C:\Program Files\Git\usr\bin"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(
            Path::new(r"C:\Program Files\Git\usr\bin\bash.exe"),
            "C:\\VC"
        ),
        r"C:\VC;C:\Program Files\Git\usr\bin"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(Path::new("/usr/bin/sh"), "C:\\VC"),
        "C:\\VC;/usr/bin"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(Path::new("/usr/bin/bash"), "C:\\VC"),
        "C:\\VC;/usr/bin"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(Path::new("/sh"), "C:\\VC"),
        "C:\\VC"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(Path::new(r"C:\VC\cl.exe"), "C:\\VC"),
        "C:\\VC"
    );
    assert_eq!(
        append_windows_posix_shell_dir_to_path(Path::new("sh.exe"), "C:\\VC"),
        "C:\\VC"
    );

    assert_eq!(
        resolve_posix_shell_from(None, None, TargetOsFamily::Linux, &|_| false),
        PathBuf::from("/bin/sh")
    );
    let linux_env =
        build_sandbox_env_for_os(sb_dir, Some(rt_dir), "/usr/bin", TargetOsFamily::Linux);
    assert!(
        linux_env
            .iter()
            .any(|(k, v)| k == "PATH" && v.contains(':'))
    );
    let linux_pre = build_shell_preamble_for_os(Path::new("cc"), TargetOsFamily::Linux);
    assert!(linux_pre.contains("COB_ON_WINDOWS='no'"));
    assert!(linux_pre.contains("COB_HAS_64_BIT_POINTER='yes'"));
    let linux_32_pre = build_shell_preamble_for_target(
        Path::new("cc"),
        TargetOsFamily::Linux,
        PointerByteWidth::Bytes4,
    );
    assert!(linux_32_pre.contains("COB_HAS_64_BIT_POINTER='no'"));
    let merged_win_env = coblang_test_runner::engine::build_windows_run_env_from(
        sb_dir,
        Some(rt_dir),
        Some("C:\\Windows"),
        &[
            (String::from("Path"), String::from("C:\\Extra")),
            (String::from("MY_VAR"), String::from("1")),
        ],
    );
    assert_eq!(merged_win_env.len(), 2);
    assert!(
        merged_win_env
            .iter()
            .any(|(k, v)| k == "PATH" && v.contains("C:\\Extra"))
    );
}

/// Verifies GNU Autotest runtime skip exit status `77` (`RawStepDisposition::Skipped` -> `TestOutcome::Skip`)
/// when `expected_exit_code != 77`, and normal `TestOutcome::Pass` when `expected_exit_code == 77`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn autotest_exit_77_runtime_skip_disposition_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-tr-exit77-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let (shim_bin, flag_arg) = if cfg!(windows) {
        (PathBuf::from("cmd"), "/C")
    } else {
        (PathBuf::from("sh"), "-c")
    };
    let cfg = RunnerConfig {
        backend: CompilerBackend::CoblangCompiled {
            compiler_bin: shim_bin.clone(),
            cobcrun_bin: shim_bin,
            compile_timeout_ms: 60_000,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let skip_manifest = simple_canary(
        "canary/autotest-skip-77",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from(flag_arg),
            via_cobcrun: true,
            args: vec![String::from("exit 77")],
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 60_000,
        })],
    );
    let rec_skip = execute_single_test(&skip_manifest, &cfg, 0)?;
    assert_eq!(rec_skip.outcome, TestOutcome::Skip);
    assert!(rec_skip.detail.contains("77"));

    let pass_77_manifest = simple_canary(
        "canary/explicit-exit-77",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from(flag_arg),
            via_cobcrun: true,
            args: vec![String::from("exit 77")],
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 77,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 60_000,
        })],
    );
    let rec_pass = execute_single_test(&pass_77_manifest, &cfg, 1)?;
    assert_eq!(rec_pass.outcome, TestOutcome::Pass);

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers `NonPassTolerance` combinators, strict status-drift/set-completeness `verify_ratchet_with_policy` rules,
/// and CLI `--require-zero-xfail` / `--require-zero-skip` / `--require-all-pass` flags.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn strict_ratchet_policies_and_zero_tolerance_cli_flags_coverage() -> Result<()> {
    assert_eq!(
        NonPassTolerance::BaselineAllowed.with_forbid_xfail(),
        NonPassTolerance::ForbidXFail
    );
    assert_eq!(
        NonPassTolerance::ForbidSkip.with_forbid_xfail(),
        NonPassTolerance::RequireAllPass
    );
    assert_eq!(
        NonPassTolerance::BaselineAllowed.with_forbid_skip(),
        NonPassTolerance::ForbidSkip
    );
    assert_eq!(
        NonPassTolerance::ForbidXFail.with_forbid_skip(),
        NonPassTolerance::RequireAllPass
    );
    assert!(NonPassTolerance::ForbidXFail.forbids_xfail());
    assert!(!NonPassTolerance::ForbidXFail.forbids_skip());
    assert!(NonPassTolerance::ForbidSkip.forbids_skip());
    assert!(!NonPassTolerance::ForbidSkip.forbids_xfail());

    let mk_rec = |id: &str, outcome: TestOutcome| TestExecutionRecord {
        id: String::from(id),
        suite: SuiteId::Canary,
        outcome,
        detail: String::from("d"),
        feature_tags: Vec::new(),
    };
    let base_text = concat!(
        "t/pass\tPASS\t\n",
        "t/xfail\tXFAIL\treason\n",
        "t/skip\tSKIP\treason\n",
        "t/missing\tPASS\t\n",
    );
    let base = decode_expectations(base_text)?;
    let bad_records = vec![
        mk_rec("t/pass", TestOutcome::Skip),
        mk_rec("t/xfail", TestOutcome::Skip),
        mk_rec("t/skip", TestOutcome::Pass),
        mk_rec("t/untracked", TestOutcome::Pass),
    ];
    let err = verify_ratchet_with_policy(
        &bad_records,
        Some(&base),
        RatchetPolicy {
            completeness: CompletenessPolicy::ExactSetParity,
            tolerance: NonPassTolerance::RequireAllPass,
        },
    );
    assert!(err.is_err());

    let drift2 = vec![mk_rec("t/skip", TestOutcome::XFail)];
    assert!(
        verify_ratchet_with_policy(
            &drift2,
            Some(&base),
            RatchetPolicy {
                completeness: CompletenessPolicy::FilteredSubsetAllowed,
                tolerance: NonPassTolerance::BaselineAllowed,
            },
        )
        .is_err()
    );

    let ok_subset = vec![mk_rec("t/pass", TestOutcome::Pass)];
    verify_ratchet_with_policy(
        &ok_subset,
        Some(&base),
        RatchetPolicy {
            completeness: CompletenessPolicy::FilteredSubsetAllowed,
            tolerance: NonPassTolerance::RequireAllPass,
        },
    )?;

    for flag in [
        "--require-zero-xfail",
        "--require-zero-skip",
        "--require-all-pass",
    ] {
        let cmd = parse_runner_cli(&[
            String::from("run"),
            String::from("--bundle"),
            String::from("tests/canary/canary.bundle"),
            String::from(flag),
        ])?;
        assert!(matches!(cmd, RunnerCommand::Run { ratchet: true, .. }));
    }
    Ok(())
}

/// Covers `normalize_dump_file_started_by` and `normalize_upstream_draft_manifest_for_target` across `Bytes4` and `Bytes8`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dump_started_by_and_target_draft_manifest_normalizations_coverage() -> Result<()> {
    use coblang_common::PointerByteWidth;
    use coblang_test_runner::engine::{
        normalize_dump_file_started_by, normalize_upstream_draft_manifest_for_target,
    };

    assert_eq!(
        normalize_dump_file_started_by(&[0xFF, 0xFE]),
        vec![0xFF, 0xFE]
    );
    let raw_dump = concat!(
        " Started by /tmp/sbx/prog\n",
        " Started by C:\\sbx\\prog\r\n",
        " Started by /tmp/sbx/prog.exe\n",
        " Started by C:\\sbx\\prog.exe\n",
        " Started by ./other\n",
        "Header line\n",
    );
    let norm =
        String::from_utf8_lossy(&normalize_dump_file_started_by(raw_dump.as_bytes())).into_owned();
    assert_eq!(norm.matches(" Started by ./prog").count(), 4);
    assert!(norm.contains(" Started by ./other\n"));

    let mut m97 = simple_canary(
        "gnucobol/run_file/0097_extfh_auto_conversion_fcd2_fcd3_on_32bit",
        "FCD SIZE 00100.",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "prog",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./prog"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("FCD SIZE 00100.")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 1_000,
            }),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./prog"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: vec![(String::from("other.log"), OutputMatcher::Ignore)],
                timeout_ms: 1_000,
            }),
        ],
    );
    assert_eq!(
        normalize_upstream_draft_manifest_for_target(&m97, PointerByteWidth::Bytes4).steps,
        m97.steps
    );
    let m97_64 = normalize_upstream_draft_manifest_for_target(&m97, PointerByteWidth::Bytes8);
    assert_ne!(m97_64.steps, m97.steps);
    m97.id = String::from("gnucobol/run_misc/0151_test_dump_feature_3");
    m97.skip_reason = Some(String::from("AT_SKIP_IF([true])"));
    if let Some(TestStep::RunBinary(rb)) = m97.steps.get_mut(1) {
        rb.expected_files.push((
            String::from("dumpall.sed"),
            OutputMatcher::Exact(String::from(
                "Last statement of \"prog\" was at line 37 of prog.cob\n0xffffffffbfbfbfbd\n",
            )),
        ));
    }
    let m151_32 = normalize_upstream_draft_manifest_for_target(&m97, PointerByteWidth::Bytes4);
    assert!(m151_32.skip_reason.is_none());
    let m151_64 = normalize_upstream_draft_manifest_for_target(&m97, PointerByteWidth::Bytes8);
    assert!(m151_64.skip_reason.is_none());
    core::hint::black_box(Ok(()))
}

/// Exercises `sha256_hex` test vectors and `extract_cache_cli_policy` CLI flag parsing.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup or valid flag parsing fails.
///
/// # Panics
///
/// Panics if any SHA-256 vector or extracted `CacheCliPolicy` assertion fails.
#[test]
fn sha256_and_cache_cli_flag_extraction_coverage() -> Result<()> {
    assert_eq!(
        coblang_test_runner::engine::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        coblang_test_runner::engine::sha256_hex(&[b'a'; 60]),
        "11ee391211c6256460b6ed375957fadd8061cafbb31daf967db875aebd5aaad4"
    );
    assert_eq!(
        coblang_test_runner::engine::sha256_hex(&[b'b'; 130]),
        "122c32a264403fb510e42b07ac1dda26e34a5c711ec8035658805408789bdd8b"
    );

    let tmp = std::env::temp_dir().join(format!("coblang-cache-flags-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mk = |xs: &[&str]| xs.iter().map(|s| String::from(*s)).collect::<Vec<String>>();
    let (bench_args, bench_pol) =
        coblang_test_runner::cli::extract_cache_cli_policy(&mk(&["benchmark", "--help"]))?;
    assert_eq!(bench_args.len(), 2);
    assert_eq!(
        bench_pol,
        coblang_test_runner::cli::CacheCliPolicy::AmbientEnv
    );

    let (nc_args, nc_pol) = coblang_test_runner::cli::extract_cache_cli_policy(&mk(&[
        "run",
        "--no-cache",
        "--bundle",
        "a.bundle",
    ]))?;
    assert_eq!(nc_args, mk(&["run", "--bundle", "a.bundle"]));
    assert_eq!(nc_pol, coblang_test_runner::cli::CacheCliPolicy::Disabled);

    let cache_root = tmp.join("cache_dir");
    let cache_str = cache_root.display().to_string();
    let (_, dir_pol) = coblang_test_runner::cli::extract_cache_cli_policy(&mk(&[
        "run",
        "--cache-dir",
        &cache_str,
    ]))?;
    assert_eq!(
        dir_pol,
        coblang_test_runner::cli::CacheCliPolicy::Directory(cache_root.clone())
    );
    let (_, eq_pol) = coblang_test_runner::cli::extract_cache_cli_policy(&mk(&[
        "summary",
        &format!("--cache-dir={cache_str}"),
    ]))?;
    assert_eq!(
        eq_pol,
        coblang_test_runner::cli::CacheCliPolicy::Directory(cache_root)
    );
    assert!(
        coblang_test_runner::cli::extract_cache_cli_policy(&mk(&["run", "--cache-dir"])).is_err()
    );
    assert!(
        coblang_test_runner::cli::extract_cache_cli_policy(&mk(&["run", "--cache-dir", "   "]))
            .is_err()
    );
    assert!(
        coblang_test_runner::cli::extract_cache_cli_policy(&mk(&["run", "--cache-dir=  "]))
            .is_err()
    );

    let mut err_buf = Vec::new();
    let mut out_buf = Vec::new();
    assert_eq!(
        run_cli(
            &mk(&["run", "--cache-dir="]),
            &tmp,
            &mut out_buf,
            &mut err_buf
        ),
        2
    );
    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Exercises `SuiteResultCache` backend fingerprinting, hit/miss replay, and `summary --cache-dir`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation or parallel test execution fails.
///
/// # Panics
///
/// Panics if any cache digest, hit/miss record parity, or CLI exit-status assertion fails.
#[test]
fn suite_result_cache_hit_miss_and_cli_summary_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-cache-cov-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let cache_root = tmp.join("cache_dir");
    let cache_str = cache_root.display().to_string();

    // Exercise `SuiteResultCache::from_environment` across all 5 `CompilerBackend` variants + `CacheCliPolicy::resolve_cache`
    let fake_bin_dir = tmp.join("bins");
    std::fs::create_dir_all(&fake_bin_dir)?;
    let fake_runner = fake_bin_dir.join("coblang-test");
    std::fs::write(&fake_runner, b"RUNNER_V1")?;
    std::fs::write(fake_bin_dir.join("coblang"), b"COBLANG_V1")?;

    let base_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("cc"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    assert!(
        coblang_test_runner::cli::CacheCliPolicy::Disabled
            .resolve_cache(&base_cfg, &[], Some(&fake_runner))
            .is_none()
    );
    assert!(
        coblang_test_runner::cli::CacheCliPolicy::AmbientEnv
            .resolve_cache(
                &base_cfg,
                &[(String::from("COBLANG_TEST_CACHE_DIR"), String::from("  "))],
                None,
            )
            .is_none()
    );
    let env_cache = coblang_test_runner::cli::CacheCliPolicy::AmbientEnv.resolve_cache(
        &base_cfg,
        &[
            (String::from("COBLANG_TEST_CACHE_DIR"), cache_str),
            (String::from("COB_SYNC"), String::from("1")),
            (String::from("PATH"), String::from("/usr/bin")),
        ],
        Some(&fake_runner),
    );
    assert!(env_cache.is_some());

    for backend in [
        CompilerBackend::InProcessScaffold,
        CompilerBackend::InProcessCompiler,
        CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-wasip1"),
            wasm_runner: coblang_test_runner::engine::WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        CompilerBackend::CoblangCompiled {
            compiler_bin: fake_bin_dir.join("coblang"),
            cobcrun_bin: fake_bin_dir.join("missing_cobcrun"),
            compile_timeout_ms: 60_000,
        },
        CompilerBackend::External {
            compiler_bin: fake_bin_dir.join("coblang"),
            cobcrun_bin: None,
            flavor: DriverFlavor::Coblang,
            diagnostic_policy: DiagnosticMessagePolicy::VerifyMessagePattern,
            compile_timeout_ms: 60_000,
        },
    ] {
        let mut c_cfg = base_cfg.clone();
        c_cfg.backend = backend;
        let built = coblang_test_runner::engine::SuiteResultCache::from_environment(
            cache_root.clone(),
            &c_cfg,
            &[],
            Some(&fake_runner),
        );
        assert_eq!(built.cache_dir(), cache_root.as_path());
        assert_eq!(built.toolchain_digest().len(), 64);
    }
    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Exercises `SuiteResultCache` hit/miss replay, corrupted `.pass` rejection, and `summary --cache-dir`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation or parallel test execution fails.
///
/// # Panics
///
/// Panics if any cache hit/miss parity or CLI exit-status assertion fails.
#[test]
fn suite_result_cache_replay_and_cli_summary_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-cache-replay-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let mk = |xs: &[&str]| xs.iter().map(|s| String::from(*s)).collect::<Vec<String>>();
    let cache_root = tmp.join("cache_dir");
    let cache_str = cache_root.display().to_string();
    let mut err_buf = Vec::new();
    let mut out_buf = Vec::new();
    let base_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("cc"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    // 4. Exercise cache miss -> store Pass -> cache hit, non-Pass skip, corrupted marker rejection, & CLI `--cache-dir`
    let (bundle_path, manifests) = build_cli_fixture_bundle(&tmp)?;
    let manual_cache = coblang_test_runner::engine::SuiteResultCache::new(
        cache_root.clone(),
        String::from("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
    );
    let recs_miss = coblang_test_runner::engine::execute_suite_parallel_cached(
        &manifests,
        &base_cfg,
        Some(&manual_cache),
    )?;
    assert_eq!(recs_miss.len(), manifests.len());
    // Second run hits cache on Pass entries and re-runs non-Pass entries
    let recs_hit = coblang_test_runner::engine::execute_suite_parallel_cached(
        &manifests,
        &base_cfg,
        Some(&manual_cache),
    )?;
    assert_eq!(recs_hit, recs_miss);

    // Corrupted `.pass` file with wrong test ID returns `None` from `lookup_pass`
    if let Some(pass_m) = manifests.first() {
        assert!(manual_cache.lookup_pass(pass_m).is_some());
        let key = manual_cache.manifest_key(pass_m);
        let shard = key.get(0..2).unwrap_or("00");
        let rec_file = cache_root.join(shard).join(format!("{key}.pass"));
        std::fs::write(&rec_file, "wrong-test-id\n")?;
        assert!(manual_cache.lookup_pass(pass_m).is_none());
    }

    // CLI `summary --cache-dir <dir>` round-trip
    out_buf.clear();
    err_buf.clear();
    let b_str = bundle_path.display().to_string();
    assert_eq!(
        run_cli(
            &mk(&[
                "summary",
                "--cache-dir",
                &cache_str,
                "--bundle",
                &b_str,
                "-j",
                "1"
            ]),
            &tmp.join("sbx_cli"),
            &mut out_buf,
            &mut err_buf,
        ),
        0
    );

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}
