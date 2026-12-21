//! Phase 1.3 canary self-tests and full unit/integration coverage for `coblang-test-runner`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{
    Capability, CompilationMode, CompileCSpec, CompileCobolSpec, DiagnosticSeverity, Dialect,
    DriverFlavor, ExpectedDiagnostic, FeatureTag, OptimizationLevel, OutputMatcher, Provenance,
    Result, RunBinarySpec, SourceFormat, SuiteId, TestManifest, TestOutcome, TestStep,
    TextEncoding, WorkspaceFile, encode_manifest_bundle,
};
use coblang_test_runner::capabilities::{
    HostCapabilities, IconvProbePolicy, TargetEndianness, classify_native_u16_bytes,
    insert_endian_capability, probe_iconv_with_binary, probe_system_iconv_candidates,
};
use coblang_test_runner::cli::{RunnerCommand, parse_runner_cli, resolve_oracle_backend, run_cli};
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, TestExecutionRecord, build_driver_cli_args,
    execute_single_test, execute_suite_parallel,
};
use coblang_test_runner::matcher::{
    DiagnosticMessagePolicy, ExcessErrorPolicy, compile_regex, normalize_lines,
    parse_compiler_diagnostics, parse_single_diagnostic_line, verify_ccvs85_report,
    verify_compile_diagnostics, verify_output,
};
use coblang_test_runner::process::{
    CommandSpec, compile_c_companion, read_optional_pipe, run_command_with_timeout,
};
use coblang_test_runner::ratchet::{
    CompletenessPolicy, NonPassTolerance, OutcomeCounts, RatchetPolicy, decode_expectations,
    emit_lit_wrappers, encode_expectations, render_summary_json, render_summary_markdown,
    snapshot_expectations, verify_ratchet, verify_ratchet_with_policy,
};

/// Creates a default [`Provenance`] record for synthetic canary manifests.
///
/// # Arguments
///
/// * `name` - Test `&str` name argument.
fn canary_prov(name: &str) -> Provenance {
    Provenance {
        upstream_repo: String::from("coblang-canary"),
        upstream_commit: String::from("HEAD"),
        source_file: format!("tests/canary/{name}.cob"),
        source_line: 1,
        original_test_name: String::from(name),
        spdx_license: String::from("Apache-2.0 WITH LLVM-exception"),
    }
}

/// Builds a baseline [`CompileCobolSpec`] for canary tests.
///
/// # Arguments
///
/// * `mode` - Test `CompilationMode` mode argument.
/// * `src` - Test `&str` src argument.
/// * `out` - Test `&str` out argument.
fn base_cobol_spec(mode: CompilationMode, src: &str, out: &str) -> CompileCobolSpec {
    CompileCobolSpec {
        mode,
        format: SourceFormat::Free,
        dialect: Dialect::Default,
        optimization: OptimizationLevel::O0,
        encoding: TextEncoding::Ascii,
        sources: vec![String::from(src)],
        include_dirs: Vec::new(),
        copy_exts: Vec::new(),
        library_dirs: Vec::new(),
        libraries: Vec::new(),
        raw_flags: Vec::new(),
        output: String::from(out),
        expected_success: true,
        expected_diagnostics: Vec::new(),
        bogus_patterns: Vec::new(),
        allow_excess_errors: false,
        prune_patterns: Vec::new(),
        env: Vec::new(),
    }
}

/// Tests diagnostic parsing, `dg-bogus`, `dg-prune-output`, and excess-error rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn diagnostic_matcher_coverage() -> Result<()> {
    assert!(compile_regex("[").is_err());
    assert_eq!(
        parse_single_diagnostic_line("plain text without colon"),
        None
    );

    let raw = r"Banner line without colon
prog.cob:12:5: error: invalid PIC
prog.cob:18: warning: truncated
cobol1: sorry, unimplemented: feature X
prog.cob:20: fatal error: stop
a:b:notnum: note: info
a:999999999999:5: note: overflow_ln
a:999999999999: note: overflow_ln2
pruned line: error: ignored
";
    let parsed = parse_compiler_diagnostics(raw, &[String::from("^pruned line")])?;
    assert_eq!(parsed.len(), 7);
    assert_eq!(parsed.first().map(|d| d.file.as_str()), Some("prog.cob"));
    assert_eq!(parsed.first().and_then(|d| d.line), Some(12));
    assert_eq!(parsed.get(1).and_then(|d| d.line), Some(18));
    assert_eq!(parsed.get(2).map(|d| d.line), Some(None));
    assert!(parse_compiler_diagnostics(raw, &[String::from("[")]).is_err());

    verify_bogus_and_message_policies(raw)?;
    verify_diagnostic_mismatch_cases()?;
    verify_output_variants()
}

/// Exercises `dg-bogus`, `dg-prune-output`, and [`DiagnosticMessagePolicy`] combinations.
///
/// # Arguments
///
/// * `raw` - Sample multi-line compiler diagnostic output.
///
/// # Errors
///
/// Returns `CoblangError` if `verify_compile_diagnostics` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_bogus_and_message_policies(raw: &str) -> Result<()> {
    assert!(
        verify_compile_diagnostics(
            raw,
            &[],
            &[String::from("invalid PIC")],
            &[],
            ExcessErrorPolicy::AllowExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )?
        .is_some()
    );
    assert!(
        verify_compile_diagnostics(
            raw,
            &[],
            &[String::from("absent_bogus")],
            &[],
            ExcessErrorPolicy::AllowExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )?
        .is_none()
    );
    assert!(
        verify_compile_diagnostics(
            raw,
            &[],
            &[String::from("[")],
            &[],
            ExcessErrorPolicy::AllowExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )
        .is_err()
    );

    let exp = vec![ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(12),
        severity: DiagnosticSeverity::Error,
        message_pattern: String::from("invalid PIC"),
    }];
    assert!(
        verify_compile_diagnostics(
            raw,
            &exp,
            &[],
            &[String::from("^pruned")],
            ExcessErrorPolicy::ForbidExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )?
        .is_some()
    );
    assert!(
        verify_compile_diagnostics(
            "prog.cob:12:5: error: invalid PIC\nprog.cob:18: warning: ok\n",
            &exp,
            &[],
            &[],
            ExcessErrorPolicy::ForbidExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )?
        .is_none()
    );
    assert!(
        verify_compile_diagnostics(
            "prog.cob:12:5: error: different wording\n",
            &exp,
            &[],
            &[],
            ExcessErrorPolicy::ForbidExcessErrors,
            DiagnosticMessagePolicy::IgnoreMessagePattern,
        )?
        .is_none()
    );
    assert!(
        verify_compile_diagnostics(
            "prog.cob:12:5: error: different wording\n",
            &exp,
            &[],
            &[],
            ExcessErrorPolicy::ForbidExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )?
        .is_some()
    );
    Ok(())
}

/// Tests file, line, empty-pattern, and malformed-regex diagnostic cases.
///
/// # Errors
///
/// Returns `CoblangError` if `verify_compile_diagnostics` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_diagnostic_mismatch_cases() -> Result<()> {
    let two_diags = vec![
        ExpectedDiagnostic {
            file: String::from("prog.cob"),
            line: Some(12),
            severity: DiagnosticSeverity::Error,
            message_pattern: String::new(),
        },
        ExpectedDiagnostic {
            file: String::from("prog.cob"),
            line: Some(16),
            severity: DiagnosticSeverity::Error,
            message_pattern: String::new(),
        },
        ExpectedDiagnostic {
            file: String::from("prog.cob"),
            line: None,
            severity: DiagnosticSeverity::Warning,
            message_pattern: String::new(),
        },
    ];
    assert!(
        verify_compile_diagnostics(
            "prog.cob:15: warning: second\nprog.cob:12: error: first\nprog.cob:16: error: third\n",
            &two_diags,
            &[],
            &[],
            ExcessErrorPolicy::ForbidExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )?
        .is_none()
    );

    for (file, line, pat) in [
        ("other.cob", Some(12), ""),
        ("prog.cob", Some(99), ""),
        ("", Some(99), ""),
    ] {
        let spec = vec![ExpectedDiagnostic {
            file: String::from(file),
            line,
            severity: DiagnosticSeverity::Error,
            message_pattern: String::from(pat),
        }];
        assert!(
            verify_compile_diagnostics(
                "prog.cob:12: error: x
",
                &spec,
                &[],
                &[],
                ExcessErrorPolicy::AllowExcessErrors,
                DiagnosticMessagePolicy::VerifyMessagePattern,
            )?
            .is_some()
        );
    }
    let bad_re = vec![ExpectedDiagnostic {
        file: String::new(),
        line: None,
        severity: DiagnosticSeverity::Error,
        message_pattern: String::from("["),
    }];
    assert!(
        verify_compile_diagnostics(
            "a:1: error: x",
            &bad_re,
            &[],
            &[],
            ExcessErrorPolicy::AllowExcessErrors,
            DiagnosticMessagePolicy::VerifyMessagePattern,
        )
        .is_err()
    );
    assert_eq!(
        ExcessErrorPolicy::from_allow_flag(true),
        ExcessErrorPolicy::AllowExcessErrors
    );
    assert_eq!(
        ExcessErrorPolicy::from_allow_flag(false),
        ExcessErrorPolicy::ForbidExcessErrors
    );
    Ok(())
}

/// Exercises all [`OutputMatcher`] arms including `Exact`, `Regex`, `NormalizedLines`, and `Ccvs85Report`.
///
/// # Errors
///
/// Returns `CoblangError` if `verify_output` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_output_variants() -> Result<()> {
    assert_eq!(verify_output(&OutputMatcher::Ignore, b"anything")?, None);
    assert_eq!(
        verify_output(
            &OutputMatcher::Exact(String::from("hi\u{000a}")),
            b"hi
"
        )?,
        None
    );
    assert!(verify_output(&OutputMatcher::Exact(String::from("hi")), b"bye")?.is_some());
    assert_eq!(
        verify_output(&OutputMatcher::Regex(String::from("^ok [0-9]+$")), b"ok 42")?,
        None
    );
    assert!(verify_output(&OutputMatcher::Regex(String::from("^ok$")), b"no")?.is_some());
    assert!(verify_output(&OutputMatcher::Regex(String::from("[")), b"no").is_err());

    assert_eq!(
        normalize_lines(
            "a
b\u{0009}

"
        ),
        "a\u{000a}b"
    );
    assert_eq!(
        verify_output(
            &OutputMatcher::NormalizedLines(String::from("hello\u{000a}")),
            b"hello

"
        )?,
        None
    );
    assert!(verify_output(&OutputMatcher::NormalizedLines(String::from("a")), b"b")?.is_some());

    let ccvs_ok = "PASS NC101A.1
MCS STATUS WORD    PASS  REC-STATUS-TEST-01
0001 TEST DELETED
NO TESTS DELETED
INSPECT NC101A.2
";
    assert_eq!(verify_ccvs85_report(ccvs_ok, 2, 1, 1), None);
    assert_eq!(
        verify_output(
            &OutputMatcher::Ccvs85Report {
                expected_pass: 2,
                expected_deleted: 1,
                expected_inspect: 1,
            },
            ccvs_ok.as_bytes()
        )?,
        None
    );
    assert!(
        verify_ccvs85_report(
            "NC101A *FAIL*
",
            0,
            0,
            0
        )
        .is_some()
    );
    assert!(
        verify_ccvs85_report(
            "SUBTEST PASS
    *INSPECT* X
    DELETED ONLY
    ",
            9,
            0,
            1
        )
        .is_some()
    );
    assert!(verify_ccvs85_report(ccvs_ok, 2, 9, 1).is_some());
    assert!(verify_ccvs85_report(ccvs_ok, 2, 1, 9).is_some());

    let footer_ok = concat!(
        "  93 OF 93 TESTS WERE EXECUTED SUCCESSFULLY\n",
        "  1 OF 2 OTHER WERE X\n",
        "  1 OF 2 TESTS NOTWERE\n",
        "  NO TEST(S) FAILED\n",
        "   2 TEST(S) DELETED\n",
        "   1 TEST(S) REQUIRE VISUAL INSPECTION\n",
        "   3 TESTS REQUIRE VISUAL INSPECTION\n",
        "   1 TESTS OTHER VISUAL INSPECTION\n",
        "   1 TESTS REQUIRE NOTVISUAL INSPECTION\n",
        "   0 TEST(S) UNKNOWN\n",
        "  XX OF 10 TESTS WERE IGNORED\n",
        "  XX TESTS REQUIRE VISUAL INSPECTION\n",
        "  trailing line after footer\n"
    );
    assert_eq!(verify_ccvs85_report(footer_ok, 93, 2, 4), None);
    assert!(verify_ccvs85_report("   1 TEST(S) FAILED\n", 0, 0, 0).is_some());
    assert!(verify_ccvs85_report("  IX101A  FAIL*  WRITE-TEST\n", 0, 0, 0).is_some());
    Ok(())
}

/// Tests [`HostCapabilities`], endianness helper, `iconv` probing, and subprocess helpers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn capabilities_and_subprocess_coverage() -> Result<()> {
    assert_eq!(classify_native_u16_bytes([1, 0]), TargetEndianness::Little);
    assert_eq!(classify_native_u16_bytes([0, 1]), TargetEndianness::Big);
    let mut set = BTreeSet::new();
    insert_endian_capability(&mut set, TargetEndianness::Big);
    assert!(set.contains(&Capability::BigEndian));
    insert_endian_capability(&mut set, TargetEndianness::Little);
    assert!(set.contains(&Capability::LittleEndian));

    let host = HostCapabilities::detect_host();
    assert!(host.supports(&Capability::PosixTools));
    assert!(host.supports(&Capability::CursesPty));
    assert!(host.supports(&Capability::Isam));
    assert!(host.supports(&Capability::Xml));
    assert!(host.supports(&Capability::Json));
    assert!(host.supports(&Capability::IconvCodepage(String::from("UTF-8"))));
    assert!(!host.supports(&Capability::IconvCodepage(String::from(
        "NO_SUCH_CHARSET_999"
    ))));
    assert!(probe_system_iconv_candidates("UTF-8"));
    assert!(!probe_system_iconv_candidates("NO_SUCH_CHARSET_999"));
    assert!(!probe_iconv_with_binary(
        Path::new("/nonexistent/iconv-bin"),
        "UTF-8"
    ));

    let explicit =
        HostCapabilities::from_explicit(&[Capability::Xml], IconvProbePolicy::ExplicitOnly);
    assert!(explicit.supports(&Capability::Xml));
    assert!(explicit.supports(&Capability::IconvCodepage(String::from("UTF-8"))));
    assert!(!explicit.supports(&Capability::IconvCodepage(String::from(
        "NO_SUCH_CHARSET_999"
    ))));
    assert_eq!(
        explicit.first_missing(&[Capability::Xml, Capability::Isam]),
        Some(&Capability::Isam)
    );
    assert_eq!(explicit.first_missing(&[Capability::Xml]), None);

    assert_eq!(read_optional_pipe::<&[u8]>(None), Vec::<u8>::new());
    assert_eq!(read_optional_pipe(Some(&b"abc"[..])), b"abc");

    let tmp = std::env::temp_dir().join(format!("coblang-proc-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    assert!(
        run_command_with_timeout(
            &CommandSpec {
                program: Path::new("/nonexistent/coblang-no-bin"),
                args: &[],
                cwd: &tmp,
                env: &[],
                stdin_bytes: &[],
                timeout_ms: 500,
                use_pty: false,
            },
            "bad-spawn"
        )
        .is_err()
    );

    std::fs::write(
        tmp.join("ok.c"),
        "int cob_helper(void) { return 42; }\u{000a}",
    )?;
    std::fs::write(tmp.join("bad.c"), "syntax error here;\u{000a}")?;
    let cc_obj = CompileCSpec {
        sources: vec![String::from("ok.c")],
        shared: false,
        output: String::from("ok.o"),
    };
    let host_cc = coblang_test_runner::process::default_host_c_compiler();
    assert_eq!(
        compile_c_companion(&cc_obj, &tmp, &host_cc, 10_000, "c1")?,
        None
    );
    let cc_so = CompileCSpec {
        sources: vec![String::from("ok.c")],
        shared: true,
        output: String::from("libok.dylib"),
    };
    assert_eq!(
        compile_c_companion(&cc_so, &tmp, &host_cc, 10_000, "c2")?,
        None
    );
    let cc_bad = CompileCSpec {
        sources: vec![String::from("bad.c")],
        shared: false,
        output: String::from("bad.o"),
    };
    assert!(compile_c_companion(&cc_bad, &tmp, &host_cc, 10_000, "c3")?.is_some());

    let slow_cc = tmp.join("slow_cc.sh");
    std::fs::write(&slow_cc, "#!/bin/sh\u{000a}sleep 5\u{000a}")?;
    mark_exec_permissions(&slow_cc)?;
    assert!(compile_c_companion(&cc_obj, &tmp, &slow_cc, 40, "c4")?.is_some());

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Builds a mock compiler used to exercise every canary scenario deterministically.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `Err(PathBuf))` when validation, decoding, or execution fails.
fn write_mock_compiler(dir: &Path) -> Result<(PathBuf, PathBuf)> {
    #[cfg(not(windows))]
    let comp = {
        let comp = dir.join("mock-coblang.sh");
        let script = r#"#!/bin/sh
MODE=exe; OUT=a.out; SRC=
while [ $# -gt 0 ]; do
  case "$1" in
    -fsyntax-only) MODE=syntax ;;
    -E|-S|-emit-llvm|-c|-m|-shared) MODE=other ;;
    -o) shift; OUT="$1" ;;
    -I|-L|-l|-ext|-copyext|-dialect) shift ;;
    -*) ;;
    *) if [ -z "$SRC" ]; then SRC="$1"; fi ;;
  esac
  shift
done
BODY=""
if [ -n "$SRC" ] && [ -f "$SRC" ]; then
  while IFS= read -r _ln || [ -n "$_ln" ]; do BODY="$BODY $_ln"; done < "$SRC"
fi
case "$BODY" in
  *TRIGGER_TIMEOUT_COMPILE*) sleep 15; exit 0 ;;
  *TRIGGER_CRASH_COMPILE*) kill -ABRT $$ ;;
  *TRIGGER_UNIMPL*) echo UNIMPLEMENTED >&2; exit 78 ;;
  *TRIGGER_SILENT_FAIL*) exit 1 ;;
  *TRIGGER_SYNTAX_ERR*) echo "$SRC:2:5: error: invalid verb" >&2; exit 1 ;;
esac
if [ "$MODE" = syntax ] || [ "$MODE" = other ]; then : > "$OUT"; exit 0; fi
case "$BODY" in
  *TRIGGER_RUNTIME_LOOP*) printf '%s\n' '#!/bin/sh' 'sleep 5' > "$OUT" ;;
  *TRIGGER_RUNTIME_CRASH*) printf '%s\n' '#!/bin/sh' 'kill -ABRT $$' > "$OUT" ;;
  *TRIGGER_FILE_ENV*) printf '%s\n' '#!/bin/sh' 'read INP' 'echo "GOT:$INP:$MY_VAR"' 'echo WRITTEN > "$DD_OUT"' > "$OUT" ;;
  *) printf '%s\n' '#!/bin/sh' 'echo "HELLO CANARY"' > "$OUT" ;;
esac
chmod +x "$OUT"
exit 0
"#;
        std::fs::write(&comp, script)?;
        mark_exec_permissions(&comp)?;
        comp
    };

    #[cfg(windows)]
    let comp = build_windows_mock_compiler_exe(dir)?;

    let cobcrun = dir.join("mock-cobcrun.sh");
    let cr_script = r#"#!/bin/sh
echo "MOD:$1:$2"
"#;
    std::fs::write(&cobcrun, cr_script)?;
    mark_exec_permissions(&cobcrun)?;
    Ok((comp, cobcrun))
}

/// Compiles native `crash_helper.exe` and `mock-coblang.exe` on Windows so `__fastfail` (`0xC0000409`)
/// crash canaries report genuine NTSTATUS termination signals.
///
/// # Arguments
///
/// * `dir` - Scratch directory receiving `.c`, `.obj`, and `.exe` files.
///
/// # Errors
///
/// Returns `CoblangError` if writing C sources or invoking `cl.exe` fails.
///
/// # Panics
///
/// Panics if `cl.exe` exits with a non-zero status code.
#[cfg(windows)]
fn build_windows_mock_compiler_exe(dir: &Path) -> Result<PathBuf> {
    let crash_c = dir.join("crash_helper.c");
    let crash_exe = dir.join("crash_helper.exe");
    std::fs::write(
        &crash_c,
        "#include <intrin.h>\nint main(void) { __fastfail(7); return 0; }\n",
    )?;
    let st_crash = Command::new("cl.exe")
        .arg("/nologo")
        .arg(&crash_c)
        .arg(format!("/Fo{}", dir.join("crash_helper.obj").display()))
        .arg(format!("/Fe{}", crash_exe.display()))
        .status()?;
    assert!(st_crash.success());

    let crash_escaped = crash_exe.to_string_lossy().replace('\\', "\\\\");
    let mock_c = dir.join("mock_coblang.c");
    let comp = dir.join("mock-coblang.exe");
    let c_src = format!(
        r##"#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <string.h>
#include <windows.h>
#include <intrin.h>

int main(int argc, char **argv) {{
    int mode = 0;
    char const *out = "a.out";
    char const *src = NULL;
    for (int i = 1; i < argc; ++i) {{
        char const *a = argv[i];
        if (strcmp(a, "-fsyntax-only") == 0) mode = 1;
        else if (strcmp(a, "-E") == 0 || strcmp(a, "-S") == 0 || strcmp(a, "-emit-llvm") == 0 ||
                 strcmp(a, "-c") == 0 || strcmp(a, "-m") == 0 || strcmp(a, "-shared") == 0) mode = 2;
        else if (strcmp(a, "-o") == 0 && i + 1 < argc) out = argv[++i];
        else if ((strcmp(a, "-I") == 0 || strcmp(a, "-L") == 0 || strcmp(a, "-l") == 0 ||
                  strcmp(a, "-ext") == 0 || strcmp(a, "-copyext") == 0 || strcmp(a, "-dialect") == 0) && i + 1 < argc) ++i;
        else if (a[0] == '-') {{}}
        else if (!src) src = a;
    }}
    char body[8192] = {{0}};
    if (src) {{
        FILE *fp = fopen(src, "rb");
        if (fp) {{ fread(body, 1, sizeof(body) - 1, fp); fclose(fp); }}
    }}
    if (strstr(body, "TRIGGER_TIMEOUT_COMPILE")) {{ Sleep(15000); return 0; }}
    if (strstr(body, "TRIGGER_CRASH_COMPILE")) {{ __fastfail(7); }}
    if (strstr(body, "TRIGGER_UNIMPL")) {{ fprintf(stderr, "UNIMPLEMENTED\n"); return 78; }}
    if (strstr(body, "TRIGGER_SILENT_FAIL")) {{ return 1; }}
    if (strstr(body, "TRIGGER_SYNTAX_ERR")) {{ fprintf(stderr, "%s:2:5: error: invalid verb\n", src ? src : ""); return 1; }}
    if (mode != 0) {{
        FILE *fo = fopen(out, "wb");
        if (fo) fclose(fo);
        return 0;
    }}
    if (strstr(body, "TRIGGER_RUNTIME_CRASH")) {{
        CopyFileA("{crash_escaped}", out, FALSE);
        return 0;
    }}
    FILE *fo = fopen(out, "wb");
    if (fo) {{
        if (strstr(body, "TRIGGER_RUNTIME_LOOP")) fprintf(fo, "#!/bin/sh\nsleep 5\n");
        else if (strstr(body, "TRIGGER_FILE_ENV")) fprintf(fo, "#!/bin/sh\nread INP\necho \"GOT:$INP:$MY_VAR\"\necho WRITTEN > \"$DD_OUT\"\n");
        else fprintf(fo, "#!/bin/sh\necho \"HELLO CANARY\"\n");
        fclose(fo);
    }}
    return 0;
}}
"##
    );
    std::fs::write(&mock_c, c_src)?;
    let st_comp = Command::new("cl.exe")
        .arg("/nologo")
        .arg(&mock_c)
        .arg(format!("/Fo{}", dir.join("mock_coblang.obj").display()))
        .arg(format!("/Fe{}", comp.display()))
        .status()?;
    assert!(st_comp.success());
    Ok(comp)
}

/// Marks `path` executable (`0o755`) on Unix hosts (verifies `path` exists on Windows).
///
/// # Arguments
///
/// * `path` - Script or binary path.
///
/// # Errors
///
/// Propagates permission or metadata I/O errors.
fn mark_exec_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    {
        let _ignored = std::fs::metadata(path)?;
    }
    Ok(())
}

/// Exercises all Phase 1.3 canary scenarios against the mock compiler and real `cobc` oracle.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn canary_suite_end_to_end_and_real_cobc_oracle() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-canary-{}", std::process::id()));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)?;
    let (mock_comp, mock_cobcrun) = write_mock_compiler(&tmp)?;

    let manifests = build_canary_manifests();
    let cfg = RunnerConfig {
        backend: CompilerBackend::External {
            compiler_bin: mock_comp,
            cobcrun_bin: Some(mock_cobcrun),
            flavor: DriverFlavor::Coblang,
            diagnostic_policy: DiagnosticMessagePolicy::VerifyMessagePattern,
            compile_timeout_ms: 8_000,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::PreserveOnFailure,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 4,
    };

    assert_eq!(execute_suite_parallel(&[], &cfg)?, Vec::new());
    let records = execute_suite_parallel(&manifests, &cfg)?;
    let by_id: BTreeMap<String, TestOutcome> =
        records.iter().map(|r| (r.id.clone(), r.outcome)).collect();

    for (id, expected) in [
        ("canary/syntax-ok", TestOutcome::Pass),
        ("canary/syntax-err", TestOutcome::Pass),
        ("canary/env-file-io", TestOutcome::Pass),
        ("canary/c-companion", TestOutcome::Pass),
        ("canary/cobcrun-mod", TestOutcome::Pass),
        ("canary/skip-explicit", TestOutcome::Skip),
        ("canary/skip-cap", TestOutcome::Skip),
        ("canary/unimpl", TestOutcome::XFail),
        ("canary/xfail-expected", TestOutcome::XFail),
        ("canary/xpass-detected", TestOutcome::XPass),
        ("canary/runtime-timeout", TestOutcome::Fail),
        ("canary/runtime_crash", TestOutcome::Fail),
        ("canary/compile-timeout", TestOutcome::Fail),
        ("canary/compile-crash", TestOutcome::Fail),
    ] {
        assert_eq!(by_id.get(id), Some(&expected), "mismatch on {id}");
    }

    exercise_driver_cli_builder();
    exercise_scaffold_engine_branches(&tmp)?;
    exercise_external_mismatch_branches(&cfg)?;
    #[cfg(unix)]
    exercise_real_cobc_oracle(&tmp)?;
    write_committed_canary_bundle()?;

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Constructs the canary [`TestManifest`] suite covering all Phase 1.3 scenarios.
fn build_canary_manifests() -> Vec<TestManifest> {
    let mut err_spec = base_cobol_spec(CompilationMode::SyntaxOnly, "prog.cob", "bad.o");
    err_spec.expected_success = false;
    err_spec.expected_diagnostics.push(ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(2),
        severity: DiagnosticSeverity::Error,
        message_pattern: String::from("invalid verb"),
    });

    let mut list = vec![
        simple_canary(
            "canary/syntax-ok",
            "OK\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        simple_canary(
            "canary/syntax-err",
            "ID.\u{000a}TRIGGER_SYNTAX_ERR\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(err_spec)],
        ),
        build_env_file_io_canary(),
        build_c_companion_canary(),
        build_cobcrun_canary(),
    ];
    list.extend(build_outcome_and_hazard_canaries());
    list
}

/// Builds the `cobcrun` dynamic module canary.
fn build_cobcrun_canary() -> TestManifest {
    simple_canary(
        "canary/cobcrun-mod",
        "OK\u{000a}",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::CompileModule,
                "prog.cob",
                "M.so",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("M"),
                via_cobcrun: true,
                args: vec![String::from("A1")],
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("MOD:M:A1\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 15_000,
            }),
        ],
    )
}

/// Builds skip, `XFAIL`, `XPASS`, timeout, and crash canaries.
fn build_outcome_and_hazard_canaries() -> Vec<TestManifest> {
    let mut explicit_skip = simple_canary(
        "canary/skip-explicit",
        "OK",
        None,
        Vec::new(),
        None,
        Vec::new(),
    );
    explicit_skip.skip_reason = Some(String::from("interactive TUI"));

    vec![
        explicit_skip,
        simple_canary(
            "canary/skip-cap",
            "OK",
            None,
            vec![Capability::IconvCodepage(String::from("NO_SUCH_CP_XYZ"))],
            None,
            Vec::new(),
        ),
        simple_canary(
            "canary/unimpl",
            "TRIGGER_UNIMPL\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "a.out",
            ))],
        ),
        simple_canary(
            "canary/xfail-expected",
            "TRIGGER_SILENT_FAIL\u{000a}",
            Some("known bug"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        simple_canary(
            "canary/xpass-detected",
            "OK\u{000a}",
            Some("fixed!"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        build_run_hazard_canary("canary/runtime-timeout", "TRIGGER_RUNTIME_LOOP\u{000a}", 80),
        build_run_hazard_canary(
            "canary/runtime_crash",
            "TRIGGER_RUNTIME_CRASH\u{000a}",
            2_000,
        ),
        simple_canary(
            "canary/compile-timeout",
            "TRIGGER_TIMEOUT_COMPILE\u{000a}",
            Some("must FAIL"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
        simple_canary(
            "canary/compile-crash",
            "TRIGGER_CRASH_COMPILE\u{000a}",
            Some("must FAIL"),
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "p.o",
            ))],
        ),
    ]
}

/// Helper building a concise single-file canary [`TestManifest`].
///
/// # Arguments
///
/// * `id` - Test `&str` id argument.
/// * `src_text` - Test `&str` src text argument.
/// * `xfail` - Test `Option<&str>` xfail argument.
/// * `caps` - Test `Vec<Capability>` caps argument.
/// * `torture` - Test `Option<Vec<OptimizationLevel>>` torture argument.
/// * `steps` - Test `Vec<TestStep>` steps argument.
fn simple_canary(
    id: &str,
    src_text: &str,
    xfail: Option<&str>,
    caps: Vec<Capability>,
    torture: Option<Vec<OptimizationLevel>>,
    steps: Vec<TestStep>,
) -> TestManifest {
    TestManifest {
        id: String::from(id),
        suite: SuiteId::Canary,
        provenance: canary_prov(id),
        files: vec![WorkspaceFile {
            relative_path: String::from("prog.cob"),
            contents: src_text.as_bytes().to_vec(),
        }],
        steps,
        torture_optimizations: torture.unwrap_or_default(),
        required_capabilities: caps,
        xfail_reason: xfail.map(String::from),
        skip_reason: None,
        feature_tags: vec![FeatureTag::StageParseSema],
        equivalent_tests: Vec::new(),
    }
}

/// Builds a multi-step canary exercising nested workspace dirs, `WriteFile`, `stdin`, `env`, torture opts, and output files.
fn build_env_file_io_canary() -> TestManifest {
    let mut m = simple_canary(
        "canary/env-file-io",
        "TRIGGER_FILE_ENV\u{000a}",
        None,
        Vec::new(),
        Some(vec![OptimizationLevel::O0, OptimizationLevel::O2]),
        vec![
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from("sub/extra.txt"),
                contents: b"seed".to_vec(),
            }),
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "app.bin",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./app.bin"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: b"STDIN_VAL\n".to_vec(),
                env: vec![
                    (String::from("MY_VAR"), String::from("ENV_VAL")),
                    (String::from("DD_OUT"), String::from("produced.txt")),
                ],
                expected_exit_code: 0,
                stdout: OutputMatcher::Regex(String::from("GOT:STDIN_VAL:ENV_VAL")),
                stderr: OutputMatcher::Exact(String::new()),
                expected_files: vec![
                    (
                        String::from("produced.txt"),
                        OutputMatcher::NormalizedLines(String::from("WRITTEN")),
                    ),
                    (
                        String::from("dumpall.txt"),
                        OutputMatcher::Exact(String::from("ok\n")),
                    ),
                ],
                timeout_ms: 15_000,
            }),
        ],
    );
    m.files.push(WorkspaceFile {
        relative_path: String::from("inc/copy.cpy"),
        contents: b"*> copybook".to_vec(),
    });
    m.files.push(WorkspaceFile {
        relative_path: String::from("dumpall.txt"),
        contents: b"ok\n".to_vec(),
    });
    m
}

/// Builds a canary compiling a companion `.c` helper with `clang` before compiling COBOL.
fn build_c_companion_canary() -> TestManifest {
    let mut m = simple_canary(
        "canary/c-companion",
        "OK\u{000a}",
        None,
        vec![Capability::CCompiler],
        None,
        vec![
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("helper.c")],
                shared: false,
                output: String::from("helper.o"),
            }),
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "app.bin",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./app.bin"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("HELLO CANARY\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 15_000,
            }),
        ],
    );
    m.files.push(WorkspaceFile {
        relative_path: String::from("helper.c"),
        contents: "int c_helper(void) { return 7; }\u{000a}"
            .as_bytes()
            .to_vec(),
    });
    m
}

/// Builds a canary whose compiled executable either loops past timeout or aborts with a signal.
///
/// # Arguments
///
/// * `id` - Test `&str` id argument.
/// * `trigger` - Test `&str` trigger argument.
/// * `timeout_ms` - Test `u64` timeout ms argument.
fn build_run_hazard_canary(id: &str, trigger: &str, timeout_ms: u64) -> TestManifest {
    simple_canary(
        id,
        trigger,
        Some("hazards must still FAIL"),
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "haz.bin",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./haz.bin"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms,
            }),
        ],
    )
}

/// Exercises `build_driver_cli_args` across all `DriverFlavor`, `CompilationMode`, `Dialect`, and `TextEncoding` variants.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_driver_cli_builder() {
    for flavor in [
        DriverFlavor::Gcobol,
        DriverFlavor::Cobc,
        DriverFlavor::Coblang,
    ] {
        for mode in [
            CompilationMode::PreprocessOnly,
            CompilationMode::SyntaxOnly,
            CompilationMode::EmitAssembly,
            CompilationMode::EmitLlvmIr,
            CompilationMode::CompileObject,
            CompilationMode::CompileModule,
            CompilationMode::BuildExecutable,
        ] {
            for dialect in [
                Dialect::Default,
                Dialect::Ibm,
                Dialect::MicroFocus,
                Dialect::Gnu,
                Dialect::Cobol2023,
                Dialect::Cobol85,
            ] {
                let mut spec = base_cobol_spec(mode, "a.cob", "out");
                spec.dialect = dialect;
                spec.format = match mode {
                    CompilationMode::SyntaxOnly => SourceFormat::Fixed,
                    CompilationMode::PreprocessOnly => SourceFormat::Auto,
                    _ => SourceFormat::Free,
                };
                spec.encoding = match mode {
                    CompilationMode::EmitAssembly => TextEncoding::Ebcdic,
                    CompilationMode::EmitLlvmIr => TextEncoding::Codepage(String::from("CP1140")),
                    _ => TextEncoding::Ascii,
                };
                spec.include_dirs = vec![String::from("inc")];
                spec.copy_exts = vec![String::from(".cpy")];
                spec.library_dirs = vec![String::from("lib")];
                spec.libraries = vec![String::from("m")];
                if mode == CompilationMode::CompileObject {
                    spec.output.clear();
                }
                let built = build_driver_cli_args(flavor, &spec, OptimizationLevel::Os);
                assert_ne!(built, Vec::<String>::new());
            }
        }
    }
}

/// Exercises `InProcessScaffold` execution paths (`XFAIL`, missing file `FAIL`, and `cobcrun` `XFAIL`).
///
/// # Arguments
///
/// * `tmp` - Test `&Path` tmp argument.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_scaffold_engine_branches(tmp: &Path) -> Result<()> {
    let scaf_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessScaffold,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let pre_existing = scaf_cfg
        .sandbox_root
        .join(format!("sbx-{}-0-canary_pre", std::process::id()));
    std::fs::create_dir_all(&pre_existing)?;

    let r_unimpl = execute_single_test(
        &simple_canary(
            "canary/pre",
            "OK",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "a.o",
            ))],
        ),
        &scaf_cfg,
        0,
    )?;
    assert_eq!(r_unimpl.outcome, TestOutcome::XFail);

    let r_missing = execute_single_test(
        &simple_canary(
            "canary/missing-src",
            "OK",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "nope.cob",
                "a.o",
            ))],
        ),
        &scaf_cfg,
        1,
    )?;
    assert_eq!(r_missing.outcome, TestOutcome::Fail);

    let r_cobcrun = execute_single_test(
        &simple_canary(
            "canary/scaf-cobcrun",
            "OK",
            None,
            Vec::new(),
            None,
            vec![TestStep::RunBinary(RunBinarySpec {
                target: String::from("MOD"),
                via_cobcrun: true,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 1_000,
            })],
        ),
        &scaf_cfg,
        2,
    )?;
    assert_eq!(r_cobcrun.outcome, TestOutcome::XFail);
    Ok(())
}

/// Covers failed C step and compile diagnostic miss on external backend.
///
/// # Arguments
///
/// * `ext_cfg` - Test `&RunnerConfig` ext cfg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `execute_single_test` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_compile_mismatch_branches(ext_cfg: &RunnerConfig) -> Result<()> {
    let bad_c = simple_canary(
        "canary/bad-c",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("missing.c")],
            shared: false,
            output: String::from("m.o"),
        })],
    );
    assert_eq!(
        execute_single_test(&bad_c, ext_cfg, 10)?.outcome,
        TestOutcome::Fail
    );

    let mut diag_spec = base_cobol_spec(CompilationMode::SyntaxOnly, "prog.cob", "a.o");
    diag_spec.expected_diagnostics.push(ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(1),
        severity: DiagnosticSeverity::Warning,
        message_pattern: String::from("never"),
    });
    let diag_miss = simple_canary(
        "canary/diag-miss",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(diag_spec)],
    );
    assert_eq!(
        execute_single_test(&diag_miss, ext_cfg, 11)?.outcome,
        TestOutcome::Fail
    );
    Ok(())
}

/// Covers runtime exit, stdout, stderr, and expected-file mismatches.
///
/// # Arguments
///
/// * `ext_cfg` - Test `&RunnerConfig` ext cfg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `exercise_compile_mismatch_branches`, `execute_single_test` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_external_mismatch_branches(ext_cfg: &RunnerConfig) -> Result<()> {
    exercise_compile_mismatch_branches(ext_cfg)?;

    for (slot, code, so, se, files) in [
        (
            12,
            99,
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            13,
            0,
            OutputMatcher::Exact(String::from("NOPE")),
            OutputMatcher::Ignore,
            Vec::new(),
        ),
        (
            14,
            0,
            OutputMatcher::Ignore,
            OutputMatcher::Exact(String::from("NOPE")),
            Vec::new(),
        ),
        (
            15,
            0,
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            vec![(String::from("missing.txt"), OutputMatcher::Ignore)],
        ),
        (
            16,
            0,
            OutputMatcher::Ignore,
            OutputMatcher::Ignore,
            vec![(
                String::from("prog.cob"),
                OutputMatcher::Exact(String::from("WRONG")),
            )],
        ),
    ] {
        let m = simple_canary(
            "canary/mismatch",
            "OK\u{000a}",
            None,
            Vec::new(),
            None,
            vec![
                TestStep::CompileCobol(base_cobol_spec(
                    CompilationMode::BuildExecutable,
                    "prog.cob",
                    "a.out",
                )),
                TestStep::RunBinary(RunBinarySpec {
                    target: String::from("./a.out"),
                    via_cobcrun: false,
                    args: Vec::new(),
                    stdin: Vec::new(),
                    env: Vec::new(),
                    expected_exit_code: code,
                    stdout: so,
                    stderr: se,
                    expected_files: files,
                    timeout_ms: 1_000,
                }),
            ],
        );
        assert_eq!(
            execute_single_test(&m, ext_cfg, slot)?.outcome,
            TestOutcome::Fail
        );
    }

    exercise_cobcrun_path_fallback(ext_cfg)
}

/// Verifies `via_cobcrun` falls back to invoking `"cobcrun"` from `PATH` when `cobcrun_bin` is `None`.
///
/// # Arguments
///
/// * `ext_cfg` - Test `&RunnerConfig` ext cfg argument.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all`, `status` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_cobcrun_path_fallback(ext_cfg: &RunnerConfig) -> Result<()> {
    let mut no_cr_cfg = ext_cfg.clone();
    if let CompilerBackend::External { cobcrun_bin, .. } = &mut no_cr_cfg.backend {
        *cobcrun_bin = None;
    }
    #[cfg(windows)]
    let cr_env = {
        let cr_dir = ext_cfg.sandbox_root.join("mock_cr_path_bin");
        std::fs::create_dir_all(&cr_dir)?;
        let cr_c = cr_dir.join("cobcrun_mock.c");
        let cr_exe = cr_dir.join("cobcrun.exe");
        std::fs::write(
            &cr_c,
            "#include <stdio.h>\nint main(void) { puts(\"cobcrun mock 1.0\"); return 0; }\n",
        )?;
        let st = Command::new("cl.exe")
            .current_dir(&cr_dir)
            .args(["/nologo", "/MD"])
            .arg(&cr_c)
            .arg(format!("/Fe:{}", cr_exe.display()))
            .status()?;
        assert!(st.success());
        let base_path = std::env::var("PATH").unwrap_or_default();
        vec![(
            String::from("PATH"),
            format!("{};{base_path}", cr_dir.display()),
        )]
    };
    #[cfg(not(windows))]
    let cr_env = Vec::new();
    let cr_default = simple_canary(
        "canary/cr-path",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("--version"),
            via_cobcrun: true,
            args: Vec::new(),
            stdin: Vec::new(),
            env: cr_env,
            expected_exit_code: 0,
            stdout: OutputMatcher::Regex(String::from("cobcrun")),
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 15_000,
        })],
    );
    assert_eq!(
        execute_single_test(&cr_default, &no_cr_cfg, 17)?.outcome,
        TestOutcome::Pass
    );
    Ok(())
}

/// Validates a real free-form COBOL program against the host `cobc` 3.2.0 oracle!
///
/// # Arguments
///
/// * `tmp` - Test `&Path` tmp argument.
///
/// # Errors
///
/// Returns `CoblangError` if `execute_single_test` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[cfg(unix)]
fn exercise_real_cobc_oracle(tmp: &Path) -> Result<()> {
    let cobol_hello = concat!(
        "IDENTIFICATION DIVISION.
",
        "PROGRAM-ID. HELLO-ORACLE.
",
        "PROCEDURE DIVISION.
",
        "    DISPLAY 'HELLO FROM COBC ORACLE'.
",
        "    STOP RUN.
"
    );
    let m = simple_canary(
        "canary/oracle-hello",
        cobol_hello,
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "hello_oracle",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./hello_oracle"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("HELLO FROM COBC ORACLE\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 10_000,
            }),
        ],
    );
    let cfg = RunnerConfig {
        backend: resolve_oracle_backend(Some("cobc"))?,
        sandbox_root: tmp.join("oracle-sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let rec = execute_single_test(&m, &cfg, 0)?;
    assert_eq!(
        rec.outcome,
        TestOutcome::Pass,
        "oracle detail: {}",
        rec.detail
    );
    Ok(())
}

/// Materializes `tests/canary/canary.bundle` in the workspace for CLI and `llvm-lit` usage.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn write_committed_canary_bundle() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let canary_dir = root.join("tests/canary");
    std::fs::create_dir_all(&canary_dir)?;
    let run_case = simple_canary(
        "canary/scaffold-run",
        "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. C2.\u{000a}PROCEDURE DIVISION.\u{000a}    DISPLAY \"CANARY-OK\".\u{000a}    STOP RUN.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "c2",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./c2"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("CANARY-OK\u{000a}")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 15_000,
            }),
        ],
    );
    let manifests = vec![
        simple_canary(
            "canary/scaffold-syntax",
            "IDENTIFICATION DIVISION.\u{000a}PROGRAM-ID. C1.\u{000a}",
            None,
            Vec::new(),
            None,
            vec![TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "c1.o",
            ))],
        ),
        run_case,
    ];
    std::fs::write(
        canary_dir.join("canary.bundle"),
        encode_manifest_bundle(&manifests),
    )?;
    Ok(())
}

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

/// Writes an executable shell script at `dir.join(name)` and returns its path.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `name` - Test `&str` name argument.
/// * `body` - Test `&str` body argument.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `mark_exec_permissions` or a downstream fallible operation fails.
fn write_exec_script(dir: &Path, name: &str, body: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, body)?;
    mark_exec_permissions(&path)?;
    Ok(path)
}

/// Builds synthetic `UNIMPL`, standalone `./a.out`, and `via_cobcrun` manifests for `CoblangCompiled` testing.
fn build_compiled_backend_manifests() -> (TestManifest, TestManifest, TestManifest) {
    let unimpl_m = simple_canary(
        "comp/unimpl",
        "UNIMPL",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "a.o",
        ))],
    );
    let exe_m = simple_canary(
        "comp/exe",
        "STANDALONE",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "a.out",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./a.out"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("EXE_OK")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 15_000,
            }),
        ],
    );
    let mod_m = simple_canary(
        "comp/mod",
        "OK",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::CompileModule,
                "prog.cob",
                "MOD.so",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("MOD"),
                via_cobcrun: true,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Exact(String::from("MOD_OK")),
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 15_000,
            }),
        ],
    );
    (unimpl_m, exe_m, mod_m)
}

/// Exercises `CompilerBackend::CoblangCompiled` across compile, standalone `./a.out`, and `via_cobcrun` module execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn coblang_compiled_backend_coverage() -> Result<()> {
    assert_eq!(coblang_test_runner::runner_smoke_check()?, 78);
    let tmp = std::env::temp_dir().join(format!("coblang-comp-be-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    let mock_comp = write_exec_script(
        &tmp,
        "mock_coblang.sh",
        "#!/bin/sh\u{000a}BODY=\"\"; if [ -f prog.cob ]; then while IFS= read -r _ln || [ -n \"$_ln\" ]; do BODY=\"$BODY $_ln\"; done < prog.cob; fi\u{000a}case \"$BODY\" in *UNIMPL*) exit 78 ;; *STANDALONE*) printf '#!/bin/sh\\nprintf \"EXE_OK\"\\nexit 0\\n' > a.out; chmod +x a.out ;; esac\u{000a}exit 0\u{000a}",
    )?;
    let mock_cobcrun_78 = write_exec_script(
        &tmp,
        "mock_cobcrun_78.sh",
        "#!/bin/sh\u{000a}echo unimpl >&2; exit 78\u{000a}",
    )?;
    let mock_cobcrun_0 = write_exec_script(
        &tmp,
        "mock_cobcrun_0.sh",
        "#!/bin/sh\u{000a}printf 'MOD_OK'\u{000a}exit 0\u{000a}",
    )?;
    let mock_cobcrun_1 =
        write_exec_script(&tmp, "mock_cobcrun_1.sh", "#!/bin/sh\u{000a}exit 1\u{000a}")?;

    let (unimpl_m, exe_m, mod_m) = build_compiled_backend_manifests();

    let mk_cfg = |cobcrun_bin| RunnerConfig {
        backend: CompilerBackend::CoblangCompiled {
            compiler_bin: mock_comp.clone(),
            cobcrun_bin,
            compile_timeout_ms: 15_000,
        },
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let cfg_78 = mk_cfg(mock_cobcrun_78);
    assert_eq!(
        execute_single_test(&unimpl_m, &cfg_78, 0)?.outcome,
        TestOutcome::XFail
    );
    assert_eq!(
        execute_single_test(&mod_m, &cfg_78, 1)?.outcome,
        TestOutcome::XFail
    );

    let cfg_0 = mk_cfg(mock_cobcrun_0);
    assert_eq!(
        execute_single_test(&exe_m, &cfg_0, 2)?.outcome,
        TestOutcome::Pass
    );
    assert_eq!(
        execute_single_test(&mod_m, &cfg_0, 3)?.outcome,
        TestOutcome::Pass
    );

    let cfg_1 = mk_cfg(mock_cobcrun_1);
    assert_eq!(
        execute_single_test(&mod_m, &cfg_1, 4)?.outcome,
        TestOutcome::XFail
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `read_optional_pipe_bounded` truncation and `InProcessCompiler` `XFail` paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn inprocess_backend_missing_bin_and_bounded_pipe_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-inproc-be-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    // Exercise `read_optional_pipe_bounded` truncation and draining when output exceeds `max_bytes`.
    let (capped, truncated) =
        coblang_test_runner::process::read_optional_pipe_bounded(Some(&b"0123456789ABCDEF"[..]), 4);
    assert!(truncated);
    assert_eq!(capped, b"0123");
    assert_eq!(
        coblang_test_runner::process::read_optional_pipe_bounded::<&[u8]>(None, 4),
        (Vec::new(), false)
    );
    assert!(
        compile_c_companion(
            &CompileCSpec {
                sources: vec![String::from("missing.c")],
                output: String::from("missing.o"),
                shared: false,
            },
            &tmp,
            Path::new("/nonexistent/coblang_missing_cc"),
            1_000,
            "comp/missing_cc",
        )
        .is_err()
    );

    // Exercise `InProcessCompiler` soft assertion mismatch -> `XFail` and missing target binary in `RunBinary`.
    let inproc_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let missing_bin_m = simple_canary(
        "comp/missing_bin",
        "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. MB.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "mb.o",
            )),
            TestStep::RunBinary(RunBinarySpec {
                target: String::from("./does_not_exist"),
                via_cobcrun: false,
                args: Vec::new(),
                stdin: Vec::new(),
                env: Vec::new(),
                expected_exit_code: 0,
                stdout: OutputMatcher::Ignore,
                stderr: OutputMatcher::Ignore,
                expected_files: Vec::new(),
                timeout_ms: 1_000,
            }),
        ],
    );
    assert_eq!(
        execute_single_test(&missing_bin_m, &inproc_cfg, 3)?.outcome,
        TestOutcome::XFail
    );
    let xfail_annot_m = simple_canary(
        "comp/xfail_annot",
        "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. XF.\u{000a}       PROCEDURE DIVISION.\u{000a}       P1.\u{000a}           BOGUSVERB X.\u{000a}",
        Some("known"),
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "xf.o",
        ))],
    );
    assert_eq!(
        execute_single_test(&xfail_annot_m, &inproc_cfg, 4)?.outcome,
        TestOutcome::XFail
    );

    let cobcrun_inproc_m = simple_canary(
        "comp/inproc_cobcrun",
        "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. IC.\u{000a}       PROCEDURE DIVISION.\u{000a}           STOP RUN.\u{000a}",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("NO_SUCH_MOD"),
            via_cobcrun: true,
            args: Vec::new(),
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 2_000,
        })],
    );
    let _ignored = execute_single_test(&cobcrun_inproc_m, &inproc_cfg, 5);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies `resolve_run_command` resolves `./prog_ext_test` to `prog_ext_test.exe` on Windows.
///
/// # Errors
///
/// Returns `CoblangError` if sandbox creation, test execution, or cleanup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(windows)]
#[test]
fn windows_exe_extension_fallback_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-win-ext-fb-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let inproc_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.clone(),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let mut with_exe_m = simple_canary(
        "comp/with_exe_ext",
        "OK",
        None,
        Vec::new(),
        None,
        vec![TestStep::RunBinary(RunBinarySpec {
            target: String::from("./prog_ext_test"),
            via_cobcrun: false,
            args: Vec::new(),
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 5_000,
        })],
    );
    with_exe_m.files.push(WorkspaceFile {
        relative_path: String::from("prog_ext_test.exe"),
        contents: b"#!/bin/sh\nexit 0\n".to_vec(),
    });
    assert_eq!(
        execute_single_test(&with_exe_m, &inproc_cfg, 6)?.outcome,
        TestOutcome::Pass
    );
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies [`coblang_test_runner::engine::locate_cobcrun_shim`] across missing, parent, and direct shim paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn locate_cobcrun_shim_paths_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-shim-loc-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let shim_sub = tmp.join("deps");
    std::fs::create_dir_all(&shim_sub)?;
    let shim_name = if cfg!(windows) {
        "cobcrun-shim.exe"
    } else {
        "cobcrun-shim"
    };

    assert_eq!(
        coblang_test_runner::engine::locate_cobcrun_shim(None),
        PathBuf::from(shim_name)
    );
    assert_eq!(
        coblang_test_runner::engine::locate_cobcrun_shim(Some(Path::new("/"))),
        PathBuf::from(shim_name)
    );
    assert_eq!(
        coblang_test_runner::engine::locate_cobcrun_shim(Some(Path::new("/single_level"))),
        PathBuf::from(shim_name)
    );
    assert_eq!(
        coblang_test_runner::engine::locate_cobcrun_shim(Some(&shim_sub.join("runner"))),
        PathBuf::from(shim_name)
    );
    let up_shim = tmp.join(shim_name);
    std::fs::write(&up_shim, b"")?;
    assert_eq!(
        coblang_test_runner::engine::locate_cobcrun_shim(Some(&shim_sub.join("runner"))),
        up_shim
    );
    let direct_shim = shim_sub.join(shim_name);
    std::fs::write(&direct_shim, b"")?;
    assert_eq!(
        coblang_test_runner::engine::locate_cobcrun_shim(Some(&shim_sub.join("runner"))),
        direct_shim
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `Vt100Screen` ANSI state transitions, prompt matching, bell handling, and `drain_nonblocking_pty`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn vt100_screen_and_drain_nonblocking_pty_coverage() -> Result<()> {
    use coblang_test_runner::process::{Vt100Screen, drain_nonblocking_pty};

    let mut vt = Vt100Screen::default();
    // Control bytes (< 0x20), ESC non-'[', CSI with intermediate byte, CSI 'm', CSI 'J', CR/LF, CSI 'H'.
    vt.feed(b"\x01\x1bM\x1b[?25l\x1b[31m\x1b[2J\r\n\x1b[3;5HFunction key 01");
    let mut paused = false;
    assert_eq!(vt.next_operator_input(&mut paused), Some(&b"\x1bOP"[..]));

    vt.feed(b"\x1b[2J\x1b[1;1Henter 'AB'\r\n");
    assert_eq!(vt.next_operator_input(&mut paused), Some(&b"AB\r"[..]));

    // Bell fallback when no row/screen prompt rule matches.
    vt.feed(b"\x1b[2J\x07");
    assert_eq!(
        vt.next_operator_input(&mut paused),
        Some(&b"YYYYYYYYYY\r"[..])
    );
    // Default CR fallback when neither prompt nor bell is active.
    assert_eq!(vt.next_operator_input(&mut paused), Some(&b"\r"[..]));

    // One-shot TIMEOUT TEST pause returns None first, then SCREEN_PROMPT_RULES reply on second poll.
    vt.feed(b"\x1b[1;1HTIMEOUT TEST");
    assert_eq!(vt.next_operator_input(&mut paused), None);
    assert_eq!(vt.next_operator_input(&mut paused), Some(&b"ABCDEFGHY"[..]));

    // `WAIT UNTIL THE END` banner holds operator input even across `\x1b[2J` screen clears until `ANSWER Y OR N` arrives.
    let mut vt_wait = Vt100Screen::default();
    let mut wait_paused = false;
    vt_wait.feed(b"WAIT UNTIL THE END TO ANSWER-TEXT PROMPT.\x1b[2J");
    assert_eq!(vt_wait.next_operator_input(&mut wait_paused), None);
    vt_wait.feed(b"\r\nANSWER Y OR N");
    assert_eq!(
        vt_wait.next_operator_input(&mut wait_paused),
        Some(&b"Y\r"[..])
    );

    // Exercise `drain_nonblocking_pty` on a non-empty stream followed by empty/EOF.
    #[cfg(not(windows))]
    {
        let tmp = std::env::temp_dir().join(format!("coblang-vt-drain-{}", std::process::id()));
        std::fs::create_dir_all(&tmp)?;
        let log_path = tmp.join("pty.bin");
        std::fs::write(&log_path, b"HELLO")?;
        let mut f = std::fs::File::open(&log_path)?;
        assert!(drain_nonblocking_pty(&mut f, &mut vt));
        assert!(!drain_nonblocking_pty(&mut f, &mut vt));
        std::fs::remove_dir_all(&tmp)?;
    }
    #[cfg(windows)]
    {
        use std::io::Write as _;
        use std::os::windows::io::OwnedHandle;

        let (rd, mut wr) = std::io::pipe()?;
        wr.write_all(b"HELLO")?;
        let mut f = std::fs::File::from(OwnedHandle::from(rd));
        assert!(drain_nonblocking_pty(&mut f, &mut vt));
        assert!(!drain_nonblocking_pty(&mut f, &mut vt));
    }
    Ok(())
}

/// Exercises `run_command_with_timeout` with `use_pty: true` across interactive replies, `TIMEOUT TEST` pause,
/// timeout kills, initial `stdin_bytes`/`env`, and missing-executable spawn errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn run_pty_command_with_timeout_coverage() -> Result<()> {
    use coblang_test_runner::process::{CommandSpec, run_command_with_timeout};

    let tmp = std::env::temp_dir().join(format!("coblang-pty-proc-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    // 1. Spawn failure on missing binary.
    let bad_spec = CommandSpec {
        program: Path::new("/nonexistent/coblang_pty_missing_bin"),
        args: &[],
        cwd: &tmp,
        env: &[(String::from("K"), String::from("V"))],
        stdin_bytes: b"",
        timeout_ms: 1_000,
        use_pty: true,
    };
    assert!(run_command_with_timeout(&bad_spec, "pty/bad").is_err());

    let host_os = if cfg!(windows) {
        coblang_common::TargetOsFamily::Windows
    } else {
        coblang_common::TargetOsFamily::Linux
    };
    let sh_bin = coblang_test_runner::shell_driver::resolve_posix_shell_from(
        std::env::var("COBLANG_SH_BIN").ok().as_deref(),
        std::env::var_os("PATH").as_deref(),
        host_os,
        &Path::is_file,
    );

    // 2. Interactive PTY child: emits prompt, waits for operator reply, exits 0; also exercises non-empty stdin_bytes & env.
    let args_ok = vec![
        String::from("-c"),
        String::from(
            "dd bs=1 count=1 >/dev/null 2>&1; printf '\\033[1;1HPASSWORD'; dd bs=1 count=1 >/dev/null 2>&1; exit 0",
        ),
    ];
    let ok_spec = CommandSpec {
        program: &sh_bin,
        args: &args_ok,
        cwd: &tmp,
        env: &[(String::from("PTY_EXTRA"), String::from("1"))],
        stdin_bytes: b"i",
        timeout_ms: 10_000,
        use_pty: true,
    };
    let out_ok = run_command_with_timeout(&ok_spec, "pty/ok")?;
    assert!(!out_ok.timed_out);
    assert_eq!(out_ok.exit_code, Some(0));

    // 3. `TIMEOUT TEST` pause branch (`next_operator_input` returns `None` once) followed by timeout kill.
    let args_to = vec![
        String::from("-c"),
        String::from("printf 'TIMEOUT TEST'; sleep 8"),
    ];
    let to_spec = CommandSpec {
        program: &sh_bin,
        args: &args_to,
        cwd: &tmp,
        env: &[],
        stdin_bytes: b"",
        timeout_ms: 4_000,
        use_pty: true,
    };
    let out_to = run_command_with_timeout(&to_spec, "pty/timeout")?;
    assert!(out_to.timed_out);

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Exercises `InProcessCompiler` `gcobol/` flavor selection in `engine.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_gcobol_inproc_flavor_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-eng-gcob-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let inproc_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx_inproc"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let gcob_m = simple_canary(
        "gcobol/syn_ok",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. G1.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        None,
        Vec::new(),
        None,
        vec![TestStep::CompileCobol(base_cobol_spec(
            CompilationMode::SyntaxOnly,
            "prog.cob",
            "g1.o",
        ))],
    );
    assert_eq!(
        execute_single_test(&gcob_m, &inproc_cfg, 0)?.outcome,
        TestOutcome::Pass
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises all `>` / `1>` / `2>` split and attached shell redirection shapes in `engine.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_shell_redirection_branches_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-eng-redir-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let redir_comp = write_exec_script(
        &tmp,
        "mock_redir_comp.sh",
        "#!/bin/sh\nprintf '#!/bin/sh\\nprintf \"OUT_V\"\\nprintf \"ERR_V\" >&2\\nexit 0\\n' > app.bin\nchmod +x app.bin\nexit 0\n",
    )?;
    let ext_cfg = RunnerConfig {
        backend: CompilerBackend::External {
            compiler_bin: redir_comp,
            cobcrun_bin: None,
            flavor: DriverFlavor::Coblang,
            diagnostic_policy: DiagnosticMessagePolicy::IgnoreMessagePattern,
            compile_timeout_ms: 5_000,
        },
        sandbox_root: tmp.join("sbx_ext"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };
    let mk_run = |args: &[&str], out_f: &str, err_f: &str| {
        TestStep::RunBinary(RunBinarySpec {
            target: String::from("./app.bin"),
            via_cobcrun: false,
            args: args.iter().map(|s| String::from(*s)).collect(),
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 0,
            stdout: OutputMatcher::Exact(String::new()),
            stderr: OutputMatcher::Exact(String::new()),
            expected_files: vec![
                (
                    String::from(out_f),
                    OutputMatcher::Exact(String::from("OUT_V")),
                ),
                (
                    String::from(err_f),
                    OutputMatcher::Exact(String::from("ERR_V")),
                ),
            ],
            timeout_ms: 10_000,
        })
    };
    let redir_m = simple_canary(
        "canary/redirs",
        "OK\n",
        None,
        Vec::new(),
        None,
        vec![
            TestStep::CompileCobol(base_cobol_spec(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "app.bin",
            )),
            mk_run(&[">", "so1.txt", "2>", "se1.txt"], "so1.txt", "se1.txt"),
            mk_run(&["1>", "so2.txt", "2>se2.txt", ">"], "so2.txt", "se2.txt"),
            mk_run(
                &[">so3.txt", "1>so4.txt", "2>se3.txt", "2>"],
                "so4.txt",
                "se3.txt",
            ),
        ],
    );
    assert_eq!(
        execute_single_test(&redir_m, &ext_cfg, 1)?.outcome,
        TestOutcome::Pass
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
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
#[test]
fn windows_msvc_crash_and_c_companion_helpers() {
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
#[test]
fn extract_c_top_level_function_names_all_branches() {
    let c_fns = coblang_test_runner::process::extract_c_top_level_function_names(
        "(anon);\nint proto(void);\nvoid (*fp)(void);\nint DllMain(void) { return 1; }\nint spaced (void) { return 0; }\nint real_fn_1(int (x)) { if (x) { return 1; } return 0; }\nint unclosed(",
    );
    assert_eq!(
        c_fns,
        vec![String::from("spaced"), String::from("real_fn_1")]
    );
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
            compile_timeout_ms: 5_000,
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
            timeout_ms: 5_000,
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
            timeout_ms: 5_000,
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
#[test]
fn dump_started_by_and_target_draft_manifest_normalizations_coverage() {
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
}
