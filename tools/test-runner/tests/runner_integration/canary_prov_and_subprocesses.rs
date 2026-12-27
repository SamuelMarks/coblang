//! Diagnostic matcher, capability probing, PTY/pipe subprocess, and Windows `.exe` fallback tests.

use super::driver_cli_and_bundle_writer::{simple_canary, write_exec_script};
#[cfg(windows)]
use coblang_common::WorkspaceFile;
use coblang_common::{
    Capability, CompilationMode, CompileCSpec, CompileCobolSpec, DiagnosticSeverity, Dialect,
    DriverFlavor, ExpectedDiagnostic, OptimizationLevel, OutputMatcher, Provenance, Result,
    RunBinarySpec, SourceFormat, TestOutcome, TestStep, TextEncoding,
};
use coblang_test_runner::capabilities::{
    HostCapabilities, IconvProbePolicy, TargetEndianness, classify_native_u16_bytes,
    insert_endian_capability, probe_iconv_with_binary, probe_system_iconv_candidates,
};
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, execute_single_test,
};
use coblang_test_runner::matcher::{
    DiagnosticMessagePolicy, ExcessErrorPolicy, compile_regex, normalize_lines,
    parse_compiler_diagnostics, parse_single_diagnostic_line, verify_ccvs85_report,
    verify_compile_diagnostics, verify_output,
};
use coblang_test_runner::process::{
    CommandSpec, compile_c_companion, read_optional_pipe, run_command_with_timeout,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

/// Creates a default [`Provenance`] record for synthetic canary manifests.
///
/// # Arguments
///
/// * `name` - Test `&str` name argument.
pub(crate) fn canary_prov(name: &str) -> Provenance {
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
pub(crate) fn base_cobol_spec(mode: CompilationMode, src: &str, out: &str) -> CompileCobolSpec {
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
pub(crate) fn write_mock_compiler(dir: &Path) -> Result<(PathBuf, PathBuf)> {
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
pub(crate) fn mark_exec_permissions(path: &Path) -> Result<()> {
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
            timeout_ms: 60_000,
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
        timeout_ms: 60_000,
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
            compile_timeout_ms: 60_000,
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
            timeout_ms: 60_000,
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
