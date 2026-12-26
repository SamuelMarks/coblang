//! Integration tests for `gnucobol_import` (gnucobol import).

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use coblang_common::{
    Capability, CoblangError, DiagnosticSeverity, Result, TestOutcome, encode_manifest_bundle,
};
use coblang_test_importer::gnucobol::{
    decode_quadrigraphs, extract_cobc_expected_diagnostics, import_autotest_file,
    import_gnucobol_tree, parse_m4_calls, shell_like_split,
};
use coblang_test_runner::capabilities::HostCapabilities;
#[cfg(unix)]
use coblang_test_runner::cli::resolve_oracle_backend;
#[cfg(unix)]
use coblang_test_runner::engine::execute_single_test;
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, execute_suite_parallel,
};

/// Tests quadrigraph decoding, M4 lexer/macro expansion, and M4 error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m4_parser_and_quadrigraph_coverage() -> Result<()> {
    assert_eq!(
        decode_quadrigraphs("@%:@ @S|@ @<:@ @:>@ @&t@ @@"),
        "# $ [ ]  @"
    );
    assert_eq!(
        shell_like_split(r#"export A='1 2' B="3 4" ./prog arg ; echo tail"#),
        vec!["export", "A=1 2", "B=3 4", "./prog", "arg"]
    );

    let sample = r"
# comment to eol
dnl m4 comment to eol
[top level bracket block
spanning two lines]
m4_define([MY_CHECK], [AT_CHECK([$1], [$2], [$3])])
m4_define([INCOMPLETE_DEF])
OTHER_IGNORED(1, 2)
AT_SETUP([[[nested]]], stray] )
AT_DATA([n.cob], [[[nested]]], stray])
sed -e 's/@USAGE@/DISPLAY/' tmpl.cob > early.cob
MY_CHECK([$COMPILE_ONLY (unbracketed)], 0, [ok])
AT_CLEANUP";
    let calls = parse_m4_calls(sample, "sample.at")?;
    assert_eq!(calls.len(), 5);
    assert_eq!(calls.get(2).map(|c| c.name.as_str()), Some("RAW_SHELL"));
    assert_eq!(calls.get(3).map(|c| c.name.as_str()), Some("AT_CHECK"));

    assert_eq!(
        parse_m4_calls("# comment at eof without newline", "ok.at")?,
        Vec::new()
    );
    assert_eq!(
        parse_m4_calls("sed -e 's/a/b/' in.cob > out.cob", "ok.at")?.len(),
        1
    );
    let empty_br_calls = parse_m4_calls(
        "AT_SETUP([] trailing)\nAT_CHECK([cmd], [0], [[ok]\n], [[err]tail])\nAT_CLEANUP",
        "ok.at",
    )?;
    assert_eq!(empty_br_calls.len(), 3);
    for bad_m4 in [
        "AT_SETUP([unclosed bracket",
        "AT_SETUP(unclosed paren",
        "AT_SETUP([a]# trailing comment in arg list at eof",
        "[unclosed top bracket",
        "dnl comment without newline",
    ] {
        if bad_m4.starts_with("dnl") {
            assert_eq!(parse_m4_calls(bad_m4, "ok.at")?, Vec::new());
        } else {
            assert!(parse_m4_calls(bad_m4, "bad.at").is_err());
        }
    }

    let diag_text = r"prog.cob:9: error: bad MOVE
prog.cob:11: warning: trunc
prog.cob:notnum: error: ctx
cobc: error: no line
plain
";
    let diags = extract_cobc_expected_diagnostics(diag_text);
    let summary: Vec<(DiagnosticSeverity, Option<u32>)> =
        diags.iter().map(|d| (d.severity, d.line)).collect();
    assert_eq!(
        summary,
        vec![
            (DiagnosticSeverity::Error, Some(9)),
            (DiagnosticSeverity::Warning, Some(11)),
            (DiagnosticSeverity::Error, None),
            (DiagnosticSeverity::Error, None),
        ]
    );
    Ok(())
}

/// Tests synthetic `.at` structural errors and specialized `AT_CHECK` step translations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn synthetic_autotest_edge_cases() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-gnu-syn-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    for (name, bad_at) in [
        (
            "nested.at",
            "AT_SETUP([a])\u{000a}AT_SETUP([b])\u{000a}AT_CLEANUP\u{000a}",
        ),
        ("orphan.at", "AT_CLEANUP\u{000a}"),
        ("unclosed.at", "AT_SETUP([a])\u{000a}"),
    ] {
        let p = tmp.join(name);
        std::fs::write(&p, bad_at)?;
        assert!(import_autotest_file(&p, "bad", name, "").is_err());
    }

    let rich_path = tmp.join("rich.at");
    std::fs::write(tmp.join("tmpl.cob"), "       01 X PIC 9 @USAGE@.\u{000a}")?;
    std::fs::write(&rich_path, sample_rich_autotest_script())?;
    let imported = import_autotest_file(&rich_path, "rich", "rich.at", "")?;
    assert_eq!(imported.len(), 2);
    let first = imported.first().ok_or_else(|| CoblangError::InvalidCli {
        message: String::from("missing first imported manifest"),
    })?;
    assert!(first.id.ends_with("_case"));
    assert!(first.required_capabilities.contains(&Capability::BigEndian));
    assert!(first.required_capabilities.contains(&Capability::CCompiler));

    let mini_gnu = tmp.join("mini_tests");
    std::fs::create_dir_all(mini_gnu.join("testsuite.src"))?;
    std::fs::write(mini_gnu.join("testsuite_manual.at"), "AT_INIT([m])\u{000a}")?;
    std::fs::write(mini_gnu.join("testsuite.src/README.txt"), "notes\u{000a}")?;
    std::fs::write(
        mini_gnu.join("testsuite.src/mini.at"),
        "AT_SETUP([m])\u{000a}AT_CLEANUP\u{000a}",
    )?;
    assert_eq!(import_gnucobol_tree(&mini_gnu)?.total_tests, 1);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Returns a synthetic `.at` script exercising all rare `AT_*` and `cobc`/`$CC` option shapes.
const fn sample_rich_autotest_script() -> &'static str {
    r#"
AT_SETUP([---])
RAW_SHELL()
sed -e 's/@USAGE@/DISPLAY/' tmpl.cob > pre_sed.cob
AT_DATA()
AT_SKIP_IF()
AT_XFAIL_IF()
AT_CHECK()
AT_SKIP_IF([test "$COB_BIGENDIAN" != "yes"])
AT_SKIP_IF([test "$COB_BIGENDIAN" = "yes"])
AT_SKIP_IF([test "$COB_HAS_ICONV" = "no"])
AT_XFAIL_IF([1 = 1])
AT_DATA([helper.c], [
#include <libcob.h>
int helper(void) { return 0; }
])
AT_DATA([inp.txt], [HELLO_IN
])
AT_DATA([expout], [EXPECTED_OUT
])
AT_DATA([prog.cob], [
       IDENTIFICATION DIVISION.
       PROGRAM-ID. PROG.
       PROCEDURE DIVISION.
           STOP RUN.
])
AT_CHECK([])
AT_CHECK([# comment only])
AT_CHECK([export ONLY_ENV=1])
AT_CHECK([export ONLY_ENV=2 && export DROP_ENV=9])
AT_CHECK([unset DROP_ENV])
AT_CHECK([-leading-dash])
AT_CHECK([ONLY_ENV=3 ./prog], [0], [], [])
AT_CHECK([sed short])
AT_CHECK([sed -n s/a/b/ tmpl.cob > bad1.cob])
AT_CHECK([sed -e s/a/b/ tmpl.cob to bad2.cob])
AT_CHECK([sed -e x/a/b/ tmpl.cob > bad3.cob])
AT_CHECK([sed -e s/noslash tmpl.cob > bad4.cob])
AT_CHECK([sed -e s/a/notrail tmpl.cob > bad5.cob])
AT_CHECK([sed -e 's/@USAGE@/DISPLAY/' missing.cob > bad6.cob])
AT_CHECK([sed -e 's/@USAGE@/DISPLAY/' "${TEMPLATE}/tmpl.cob" > ./post_sed.cob])
AT_CHECK([=empty_key])
AT_CHECK([BAD-KEY=1])
AT_CHECK([$CC -Wall -shared -o helper.so helper.c helper.o], [0], [], [])
AT_CHECK([$CC -o], [0], [], [])
AT_CHECK([$COBC -o], [1], [], [])
AT_CHECK([$COBC -I], [1], [], [])
AT_CHECK([$COBC -ext], [1], [], [])
AT_CHECK([$COBC -std], [1], [], [])
AT_CHECK([$COBC -std bad prog.cob;], [1], [], [])
AT_CHECK([$COBC prog.cob | $GREP -q], [0], [], [])
AT_CHECK([$COBC -std ibm-strict -std bs2000-strict -std gcos -std gcos-strict --tlines 30 -t narrow.lst -T wide.lst --copy A.CPY -cb_conf=tab-width:8 prog.cob], [0], [], [])
AT_CHECK([$COBC -x -free -fixed -I inc -Iinc2 -ext .cpy -std cobol85 -std=ibm -std=bad -Wall --tlines=0 --unknown-extra -o ./prog prog.cob < inp.txt], [0], [expout], [experr])
AT_CHECK([./prog arg1 < inp.txt], [0], [expout], [ignore])
AT_CHECK([./prog <], [0], [], [])
AT_CHECK([DD_IN=inp.txt \
$COBCRUN_DIRECT ./prog], [0], [], [])
AT_CHECK([$RUN_PROG_MANUAL $COBCRUN ./prog], [0], [], [])
AT_CHECK([TRAILING_CONT=1 \], [0], [], [])
AT_CHECK([cat])
AT_CHECK([cat ./out.txt], [0], [DONE])
AT_DATA([ref_step], [STEP_REF])
AT_CHECK([$DIFF ref_step ./out.txt], [0])
AT_CHECK([$DIFF ref_step ./out.txt], [1])
AT_CHECK([$DIFF only_one_arg], [0])
AT_CHECK([$DIFF expout ./out2.txt], [0])
AT_DATA([prog.cob], [OVERWRITTEN])
AT_CLEANUP

AT_SETUP([cob files without AT_CHECK])
AT_DATA([only.cob], [       IDENTIFICATION DIVISION.])
AT_CLEANUP
"#
}

/// Imports all 38 real `GnuCOBOL` `.at` files + 3 standalone `.cob` files, dry-runs all 1,556 tests, and runs `cobc` oracle!
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn import_full_gnucobol_suite_and_verify_oracle() -> Result<()> {
    let _suite_guard = super::lock_full_import_suite();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let gnu_root = root.join(".upstream-cache/gnucobol/tests");
    let imported = import_gnucobol_tree(&gnu_root)?;

    assert_eq!(imported.by_file.len(), 39);
    assert_eq!(imported.total_tests, 1556);

    let out_dir = std::env::temp_dir().join(format!("coblang-gnu-bundles-{}", std::process::id()));
    std::fs::create_dir_all(&out_dir)?;
    let mut all_manifests = Vec::with_capacity(imported.total_tests);
    for (stem, list) in &imported.by_file {
        let bundle_path = out_dir.join(format!("{stem}.bundle"));
        std::fs::write(bundle_path, encode_manifest_bundle(list))?;
        all_manifests.extend(list.iter().cloned());
    }
    std::fs::remove_dir_all(&out_dir)?;

    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessScaffold,
        sandbox_root: std::env::temp_dir().join("coblang-gnu-dryrun"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 8,
    };
    let records = execute_suite_parallel(&all_manifests, &cfg)?;
    assert_eq!(records.len(), 1556);
    for rec in &records {
        assert!(
            matches!(rec.outcome, TestOutcome::XFail | TestOutcome::Skip),
            "unexpected outcome {:?} on {}: {}",
            rec.outcome,
            rec.id,
            rec.detail
        );
    }

    #[cfg(unix)]
    {
        let oracle_cfg = RunnerConfig {
            backend: resolve_oracle_backend(Some("cobc"))?,
            sandbox_root: std::env::temp_dir().join("coblang-gnu-oracle"),
            sandbox_retention: SandboxRetention::CleanAlways,
            c_compiler: PathBuf::from("clang"),
            capabilities: HostCapabilities::detect_host(),
            jobs: 1,
        };
        let syn_move_first = imported
            .by_file
            .get("syn_move")
            .and_then(|v| v.first())
            .ok_or_else(|| CoblangError::InvalidCli {
                message: String::from("missing syn_move[0]"),
            })?;
        let run_fund_first = imported
            .by_file
            .get("run_fundamental")
            .and_then(|v| v.first())
            .ok_or_else(|| CoblangError::InvalidCli {
                message: String::from("missing run_fundamental[0]"),
            })?;
        assert_eq!(
            execute_single_test(syn_move_first, &oracle_cfg, 0)?.outcome,
            TestOutcome::Pass
        );
        assert_eq!(
            execute_single_test(run_fund_first, &oracle_cfg, 1)?.outcome,
            TestOutcome::Pass
        );
        let rw_0026 = imported
            .by_file
            .get("run_reportwriter")
            .and_then(|v| {
                v.iter()
                    .find(|m| m.id.ends_with("0026_report_present_after"))
            })
            .ok_or_else(|| CoblangError::InvalidCli {
                message: String::from("missing run_reportwriter/0026"),
            })?;
        assert_eq!(
            execute_single_test(rw_0026, &oracle_cfg, 2)?.outcome,
            TestOutcome::Pass
        );
    }
    let regen_dir = std::env::temp_dir().join("coblang-ported-m18-m19");
    let _ignored = std::fs::remove_dir_all(&regen_dir);
    let _ignored = coblang_test_importer::import_and_write_all_ported_suites(
        &root.join(".upstream-cache"),
        &regen_dir,
    )?;
    Ok(())
}

/// Covers `--free`, `--fixed`, `-D X`, `-K sym`, `mkdir -p`, `AT_DATA` after `AT_CHECK`, and multi-object `.o` link steps.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn autotest_importer_multi_at_data_flags_mkdir_and_object_linking_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-imp-flags-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let at_path = tmp.join("multi_step.at");
    let at_src = r#"
AT_SETUP([multi step flags and link])
AT_DATA([caller.cob], [
PROGRAM-ID. caller.
PROCEDURE DIVISION.
    CALL "callee".
    STOP RUN.
])
AT_CHECK([mkdir -p tstdir/SUBDIR])
AT_CHECK([$COBC -c --free -D X -K callee caller.cob], [0], [], [])
AT_DATA([callee.cob], [
       IDENTIFICATION DIVISION.
       PROGRAM-ID. callee.
       PROCEDURE DIVISION.
           GOBACK.
])
AT_CHECK([mkdir ./ sub && $COBC -c --fixed callee.cob], [0], [], [])
AT_CHECK([$COBC -x -o prog caller.$COB_OBJECT_EXT callee.${COB_OBJECT_EXT}], [0], [], [])
AT_CHECK([$COBCRUN_DIRECT ./prog], [0], [], [])
AT_CLEANUP
"#;
    std::fs::write(&at_path, at_src)?;
    let manifests =
        import_autotest_file(&at_path, "run_misc", "tests/testsuite.src/run_misc.at", "")?;
    assert_eq!(manifests.len(), 1);
    let m = manifests.first().ok_or_else(|| CoblangError::InvalidCli {
        message: String::from("missing imported manifest"),
    })?;
    assert!(
        m.files
            .iter()
            .any(|f| f.relative_path == "tstdir/SUBDIR/.keep")
    );
    assert!(m.steps.iter().any(
        |s| matches!(s, coblang_common::TestStep::WriteFile(wf) if wf.relative_path == "callee.cob")
    ));
    assert!(m.steps.iter().any(
        |s| matches!(s, coblang_common::TestStep::WriteFile(wf) if wf.relative_path == "sub/.keep")
    ));
    assert!(m.steps.iter().any(|s| {
        matches!(
            s,
            coblang_common::TestStep::CompileCobol(cb)
                if cb.format == coblang_common::SourceFormat::Free
                    && cb.raw_flags.iter().any(|f| f == "-DX")
                    && cb.raw_flags.iter().any(|f| f == "-K=callee")
        )
    }));
    assert!(m.steps.iter().any(|s| {
        matches!(
            s,
            coblang_common::TestStep::CompileCobol(cb)
                if cb.mode == coblang_common::CompilationMode::BuildExecutable
                    && cb.output == "prog"
                    && cb.sources == vec![String::from("caller.o"), String::from("callee.o")]
        )
    }));
    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Verifies M4 macro expansion errors, sibling `.cob` directory errors, and `import_gnucobol_tree` I/O failures.
///
/// # Errors
///
/// Returns [`CoblangError`] if temporary directory creation fails.
///
/// # Panics
///
/// Panics if any malformed M4 input or missing/invalid tree path unexpectedly succeeds.
#[test]
fn gnucobol_importer_error_propagation_branches() -> Result<()> {
    assert!(
        parse_m4_calls(
            "m4_define([BAD_MAC], [AT_CHECK(unclosed])\nBAD_MAC([])\n",
            "bad.at",
        )
        .is_err()
    );

    let tmp = std::env::temp_dir().join(format!("coblang-gnu-err-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    assert!(import_autotest_file(&tmp.join("missing.at"), "m", "m.at", "").is_err());

    let unclosed_at = tmp.join("unclosed.at");
    std::fs::write(&unclosed_at, "AT_SETUP([unclosed")?;
    assert!(import_autotest_file(&unclosed_at, "u", "u.at", "").is_err());

    let bad_tpl_dir = tmp.join("tpl_err");
    std::fs::create_dir_all(bad_tpl_dir.join("dir_as_tpl.cob"))?;
    let ok_at = bad_tpl_dir.join("ok.at");
    std::fs::write(&ok_at, "AT_SETUP([t])\nAT_CLEANUP\n")?;
    assert!(import_autotest_file(&ok_at, "ok", "ok.at", "").is_err());

    let tree = tmp.join("gnu_tree");
    std::fs::create_dir_all(&tree)?;
    assert!(import_gnucobol_tree(&tree).is_err());

    std::fs::write(tree.join("testsuite_manual.at"), "")?;
    assert!(import_gnucobol_tree(&tree).is_err());

    let src_dir = tree.join("testsuite.src");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::write(src_dir.join("broken.at"), "AT_SETUP([unclosed")?;
    assert!(import_gnucobol_tree(&tree).is_err());
    std::fs::remove_file(src_dir.join("broken.at"))?;

    std::fs::create_dir_all(src_dir.join("dir_standalone.cob"))?;
    assert!(import_gnucobol_tree(&tree).is_err());

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}
