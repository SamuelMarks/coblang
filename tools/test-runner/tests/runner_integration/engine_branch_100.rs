//! Unit and integration branch-closure tests for `coblang_test_runner::engine`.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{
    Capability, CompilationMode, CompileCSpec, CompileCobolSpec, DiagnosticSeverity, Dialect,
    DriverFlavor, ExpectedDiagnostic, OptimizationLevel, OutputMatcher, PointerByteWidth,
    Provenance, Result, RunBinarySpec, SourceFormat, SuiteId, TestManifest, TestOutcome, TestStep,
    TextEncoding, WorkspaceFile,
};
use coblang_scaffold_driver::execute_compiler_driver;
use coblang_test_runner::capabilities::HostCapabilities;
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, WasmRunnerMode, execute_single_test,
    normalize_upstream_draft_manifest, normalize_upstream_draft_manifest_for_target,
};

/// Monotonic counter for isolated temporary directories in this test binary.
static ENG100_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated temporary directory for `engine_branch_100` tests.
///
/// # Errors
///
/// Propagates filesystem directory creation failures.
fn make_temp_dir() -> Result<PathBuf> {
    let seq = ENG100_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-eng-100-{}-{seq}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Builds a synthetic [`TestManifest`] for engine unit and integration tests.
///
/// # Arguments
///
/// * `id` - Canonical test ID.
/// * `suite` - Owning [`SuiteId`].
/// * `files` - Workspace files.
/// * `steps` - Ordered [`TestStep`] pipeline.
fn build_manifest(
    id: &str,
    suite: SuiteId,
    files: Vec<WorkspaceFile>,
    steps: Vec<TestStep>,
) -> TestManifest {
    TestManifest {
        id: String::from(id),
        suite,
        provenance: Provenance {
            upstream_repo: String::from("coblang-canary"),
            upstream_commit: String::from("HEAD"),
            source_file: String::from("tests/canary/eng100.cob"),
            source_line: 1,
            original_test_name: String::from("eng100"),
            spdx_license: String::from("Apache-2.0 WITH LLVM-exception"),
        },
        feature_tags: Vec::new(),
        required_capabilities: Vec::new(),
        xfail_reason: None,
        skip_reason: Some(String::from("draft")),
        torture_optimizations: Vec::new(),
        equivalent_tests: Vec::new(),
        files,
        steps,
    }
}

/// Builds a default free-format [`CompileCobolSpec`].
///
/// # Arguments
///
/// * `mode` - Compilation pipeline stage.
/// * `source` - Relative COBOL source path.
/// * `output` - Output path string.
/// * `expected_success` - Whether compilation is expected to succeed.
fn make_cobol_step(
    mode: CompilationMode,
    source: &str,
    output: &str,
    expected_success: bool,
) -> CompileCobolSpec {
    CompileCobolSpec {
        sources: vec![String::from(source)],
        mode,
        dialect: Dialect::Default,
        format: SourceFormat::Free,
        optimization: OptimizationLevel::O0,
        encoding: TextEncoding::Ascii,
        include_dirs: Vec::new(),
        copy_exts: Vec::new(),
        library_dirs: Vec::new(),
        libraries: Vec::new(),
        raw_flags: Vec::new(),
        output: String::from(output),
        env: Vec::new(),
        expected_success,
        expected_diagnostics: Vec::new(),
        bogus_patterns: Vec::new(),
        prune_patterns: Vec::new(),
        allow_excess_errors: true,
    }
}

/// Builds a default [`RunBinarySpec`] for `target`.
///
/// # Arguments
///
/// * `target` - Target executable path relative to sandbox.
/// * `stdout` - Expected stdout matcher.
/// * `stderr` - Expected stderr matcher.
fn make_run_step(target: &str, stdout: OutputMatcher, stderr: OutputMatcher) -> RunBinarySpec {
    RunBinarySpec {
        target: String::from(target),
        args: Vec::new(),
        stdin: Vec::new(),
        env: Vec::new(),
        timeout_ms: 60_000,
        via_cobcrun: false,
        expected_exit_code: 0,
        stdout,
        stderr,
        expected_files: Vec::new(),
    }
}

/// Packs a single relocatable `.o` buffer into a minimal Unix `!<arch>\n` `.a` archive.
///
/// # Arguments
///
/// * `member_name` - Archive member filename.
/// * `member_bytes` - Raw `.o` bytes.
fn build_minimal_ar_archive(member_name: &str, member_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(68 + member_bytes.len() + 2);
    out.extend_from_slice(b"!<arch>\n");
    let name_field = format!("{member_name}/");
    let header = format!(
        "{name_field:<16}{ts:<12}{uid:<6}{gid:<6}{mode:<8}{size:<10}`\n",
        ts = "0",
        uid = "0",
        gid = "0",
        mode = "100644",
        size = member_bytes.len()
    );
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(member_bytes);
    if !member_bytes.len().is_multiple_of(2) {
        out.push(b'\n');
    }
    out
}

/// Builds a self-contained `wasm32-unknown-unknown` runtime stub sysroot and mock `wasmtime`
/// executable inside `tmp` so WebAssembly cross-target runner coverage never skips on any host.
///
/// # Arguments
///
/// * `tmp` - Per-test scratch directory.
///
/// # Errors
///
/// Propagates I/O errors when assembling `libcoblang_rt.a` or compiling the `wasmtime` stub.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn build_self_contained_wasm32_env(tmp: &Path) -> Result<(PathBuf, PathBuf)> {
    let asm_dir = tmp.join("rt_asm");
    let sys_dir = tmp.join("stub_sysroot");
    fs::create_dir_all(&asm_dir)?;
    fs::create_dir_all(&sys_dir)?;

    let rt_asm = concat!(
        "\t.text\n",
        "\t.globl\tcoblang_rt_enter_call\n\t.type\tcoblang_rt_enter_call,@function\n",
        "coblang_rt_enter_call:\n\t.functype\tcoblang_rt_enter_call () -> ()\n\tend_function\n",
        "\t.globl\tcoblang_rt_leave_call\n\t.type\tcoblang_rt_leave_call,@function\n",
        "coblang_rt_leave_call:\n\t.functype\tcoblang_rt_leave_call () -> ()\n\tend_function\n",
        "\t.globl\tcoblang_rt_is_subprogram\n\t.type\tcoblang_rt_is_subprogram,@function\n",
        "coblang_rt_is_subprogram:\n\t.functype\tcoblang_rt_is_subprogram () -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_m12_enter_module\n\t.type\tcoblang_rt_m12_enter_module,@function\n",
        "coblang_rt_m12_enter_module:\n\t.functype\tcoblang_rt_m12_enter_module (i32, i32, i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_m12_leave_module\n\t.type\tcoblang_rt_m12_leave_module,@function\n",
        "coblang_rt_m12_leave_module:\n\t.functype\tcoblang_rt_m12_leave_module () -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_register_static_entry\n\t.type\tcoblang_rt_register_static_entry,@function\n",
        "coblang_rt_register_static_entry:\n\t.functype\tcoblang_rt_register_static_entry (i32, i32, i32, i32, i32) -> ()\n\tend_function\n",
        "\t.globl\tcoblang_rt_wasm_preinit\n\t.type\tcoblang_rt_wasm_preinit,@function\n",
        "coblang_rt_wasm_preinit:\n\t.functype\tcoblang_rt_wasm_preinit () -> ()\n\tend_function\n",
        "\t.globl\tcoblang_rt_current_narg\n\t.type\tcoblang_rt_current_narg,@function\n",
        "coblang_rt_current_narg:\n\t.functype\tcoblang_rt_current_narg () -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_get_call_param\n\t.type\tcoblang_rt_get_call_param,@function\n",
        "coblang_rt_get_call_param:\n\t.functype\tcoblang_rt_get_call_param (i64, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_resolve_entry\n\t.type\tcoblang_rt_resolve_entry,@function\n",
        "coblang_rt_resolve_entry:\n\t.functype\tcoblang_rt_resolve_entry (i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_call_invoke\n\t.type\tcoblang_rt_call_invoke,@function\n",
        "coblang_rt_call_invoke:\n\t.functype\tcoblang_rt_call_invoke (i32, i32, i64, i32, i32, i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_push_call_frame\n\t.type\tcoblang_rt_push_call_frame,@function\n",
        "coblang_rt_push_call_frame:\n\t.functype\tcoblang_rt_push_call_frame (i32, i32, i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_pop_call_frame\n\t.type\tcoblang_rt_pop_call_frame,@function\n",
        "coblang_rt_pop_call_frame:\n\t.functype\tcoblang_rt_pop_call_frame (i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_m13_set_turn\n\t.type\tcoblang_rt_m13_set_turn,@function\n",
        "coblang_rt_m13_set_turn:\n\t.functype\tcoblang_rt_m13_set_turn (i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_m13_set_stmt_loc\n\t.type\tcoblang_rt_m13_set_stmt_loc,@function\n",
        "coblang_rt_m13_set_stmt_loc:\n\t.functype\tcoblang_rt_m13_set_stmt_loc (i32, i32, i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_m13_check_fatal_unhandled\n\t.type\tcoblang_rt_m13_check_fatal_unhandled,@function\n",
        "coblang_rt_m13_check_fatal_unhandled:\n\t.functype\tcoblang_rt_m13_check_fatal_unhandled (i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_prepare_stop_run\n\t.type\tcoblang_rt_prepare_stop_run,@function\n",
        "coblang_rt_prepare_stop_run:\n\t.functype\tcoblang_rt_prepare_stop_run (i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcoblang_rt_call_dynamic\n\t.type\tcoblang_rt_call_dynamic,@function\n",
        "coblang_rt_call_dynamic:\n\t.functype\tcoblang_rt_call_dynamic (i32, i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcob_init\n\t.type\tcob_init,@function\n",
        "cob_init:\n\t.functype\tcob_init (i32, i32) -> ()\n\tend_function\n",
        "\t.globl\tcob_init_nomain\n\t.type\tcob_init_nomain,@function\n",
        "cob_init_nomain:\n\t.functype\tcob_init_nomain () -> ()\n\tend_function\n",
        "\t.globl\tcob_tidy\n\t.type\tcob_tidy,@function\n",
        "cob_tidy:\n\t.functype\tcob_tidy () -> ()\n\tend_function\n",
        "\t.globl\tcob_malloc\n\t.type\tcob_malloc,@function\n",
        "cob_malloc:\n\t.functype\tcob_malloc (i32) -> (i32)\n\ti32.const\t0\n\tend_function\n",
        "\t.globl\tcob_free\n\t.type\tcob_free,@function\n",
        "cob_free:\n\t.functype\tcob_free (i32) -> ()\n\tend_function\n",
        "\t.globl\texit\n\t.type\texit,@function\n",
        "exit:\n\t.functype\texit (i32) -> ()\n\tend_function\n",
        "\t.globl\tposix_exit\n\t.type\tposix_exit,@function\n",
        "posix_exit:\n\t.functype\tposix_exit (i32) -> ()\n\tend_function\n",
    );
    fs::write(asm_dir.join("rt_stub.s"), rt_asm)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = execute_compiler_driver(
        DriverFlavor::Coblang,
        &[
            String::from("-c"),
            String::from("--target=wasm32-unknown-unknown"),
            String::from("rt_stub.s"),
            String::from("-o"),
            String::from("rt_stub.o"),
        ],
        &[],
        &asm_dir,
        &mut out,
        &mut err,
    );
    assert_eq!(rc, 0, "rt_stub.s err: {}", String::from_utf8_lossy(&err));
    let obj_bytes = fs::read(asm_dir.join("rt_stub.o"))?;
    fs::write(
        sys_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt32.o", &obj_bytes),
    )?;

    let wt_rs = tmp.join("fake_wt.rs");
    let wt_bin = tmp.join(if cfg!(windows) {
        "fake_wt.exe"
    } else {
        "fake_wt"
    });
    fs::write(
        &wt_rs,
        "fn main() { if std::env::args().any(|a| a == \"--invoke\") { println!(\"RMOD-HI\\n4\"); } }\n",
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&wt_rs)
            .arg("-o")
            .arg(&wt_bin)
            .status()?
            .success()
    );
    Ok((sys_dir, wt_bin))
}

/// Covers [`normalize_upstream_draft_manifest`] for `0079` (`replace_manifest_file_text` UTF-8,
/// non-UTF-8, and filename-mismatch branches) and `0138_turn_ec_i_o` stderr rewriting.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn normalize_upstream_run_file_0079_and_0138_arms() -> Result<()> {
    let m0079 = build_manifest(
        "gnucobol/run_file/0079_indexed_file_with_lock_automatic_1",
        SuiteId::GnuCobol,
        vec![
            WorkspaceFile {
                relative_path: String::from("other.cob"),
                contents: b"if fs not = \"61\"".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("prog2.cob"),
                contents: b"if fs not = \"61\"".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("prog2.cob"),
                contents: vec![0xFF, 0xFE],
            },
        ],
        Vec::new(),
    );
    let n0079 = normalize_upstream_draft_manifest(&m0079);
    assert!(
        n0079
            .required_capabilities
            .contains(&Capability::PosixTools)
    );
    assert_eq!(
        n0079.files.get(1).map(|f| f.contents.as_slice()),
        Some(b"if fs not = \"51\"".as_slice())
    );
    assert_eq!(
        n0079.files.get(2).map(|f| f.contents.as_slice()),
        Some([0xFF_u8, 0xFE].as_slice())
    );

    let m0138 = build_manifest(
        "gnucobol/run_file/0138_turn_ec_i_o",
        SuiteId::GnuCobol,
        vec![WorkspaceFile {
            relative_path: String::from("prog.cob"),
            contents: b">>TURN EC-I-O CHECKING ON\n".to_vec(),
        }],
        vec![
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::BuildExecutable,
                "prog.cob",
                "prog",
                true,
            )),
            TestStep::RunBinary(make_run_step(
                "prog",
                OutputMatcher::Ignore,
                OutputMatcher::Exact(String::from("prog.cob:61: error")),
            )),
            TestStep::RunBinary(make_run_step(
                "prog",
                OutputMatcher::Ignore,
                OutputMatcher::Ignore,
            )),
        ],
    );
    let n0138 = normalize_upstream_draft_manifest(&m0138);
    assert_eq!(
        n0138.files.first().map(|f| f.contents.as_slice()),
        Some(b">>TURN EC-I-O CHECKING OFF\n".as_slice())
    );

    let m0089 = build_manifest(
        "gnucobol/run_file/0089_extfh_line_sequential_files_direct_extfh",
        SuiteId::GnuCobol,
        Vec::new(),
        Vec::new(),
    );
    assert!(matches!(
        normalize_upstream_draft_manifest_for_target(&m0089, PointerByteWidth::Bytes8),
        Cow::Borrowed(_)
    ));

    let m0097 = build_manifest(
        "gnucobol/run_file/0097_extfh_auto_conversion_fcd2_fcd3_on_32bit",
        SuiteId::GnuCobol,
        Vec::new(),
        vec![TestStep::WriteFile(WorkspaceFile {
            relative_path: String::from("prog.cob"),
            contents: b"IDENTIFICATION DIVISION.\n".to_vec(),
        })],
    );
    assert!(matches!(
        normalize_upstream_draft_manifest_for_target(&m0097, PointerByteWidth::Bytes8),
        Cow::Owned(_)
    ));
    core::hint::black_box(Ok(()))
}

/// Covers [`normalize_upstream_draft_manifest`] across `0106`, `0108`, and `0109` file-locking IDs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn normalize_upstream_run_file_locking_arms() -> Result<()> {
    for id in [
        "gnucobol/run_file/0106_relative_file_locking",
        "gnucobol/run_file/0108_indexed_file_locking",
        "gnucobol/run_file/0109_relative_file_locking",
    ] {
        let m = build_manifest(
            id,
            SuiteId::GnuCobol,
            vec![WorkspaceFile {
                relative_path: String::from("prog.cob"),
                contents: b"MOVE 1 TO SLP-TIME\nMOVE 2 TO SLP-TIME\nBINARY-SHORT UNSIGNED VALUE 1\n           OPEN INPUT SHARING NO OTHER RETRY 10 SECONDS FLATFILE.\n           OPEN INPUT SHARING NO OTHER RETRY 2 SECONDS FLATFILE.\n".to_vec(),
            }],
            vec![
                TestStep::CompileCobol(make_cobol_step(
                    CompilationMode::BuildExecutable,
                    "prog.cob",
                    "prog",
                    true,
                )),
                TestStep::RunBinary(make_run_step(
                    "prog",
                    OutputMatcher::Ignore,
                    OutputMatcher::Ignore,
                )),
            ],
        );
        let norm = normalize_upstream_draft_manifest(&m);
        assert!(norm.skip_reason.is_none());
        assert!(norm.required_capabilities.contains(&Capability::PosixTools));
    }
    core::hint::black_box(Ok(()))
}

/// Covers [`normalize_upstream_draft_manifest`] across all `run_manual_screen/*`, `run_misc/*`,
/// and `run_refmod/*` IDs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn normalize_upstream_screen_misc_and_refmod_draft_manifests_all_arms() -> Result<()> {
    let diag = ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(4),
        severity: DiagnosticSeverity::Error,
        message_pattern: String::from("err"),
    };
    for id in [
        "gnucobol/run_manual_screen/0019_screen_background_foreground_colour_via_color",
        "gnucobol/run_manual_screen/0060_cursor_clause",
        "gnucobol/run_manual_screen/0061_crt_status_clause",
        "gnucobol/run_manual_screen/0062_crt_status_clause",
        "gnucobol/run_misc/0008_currency_sign_with_picture_symbol",
        "gnucobol/run_misc/0014_external_data_item_size_mismatch",
        "gnucobol/run_misc/0193_test_cobol_c_interface",
        "gnucobol/run_refmod/0012_reference_modification_checks_in_group",
        "gcobol/group2/CONTINUE_AFTER_1_SECONDS",
    ] {
        let mut cb = make_cobol_step(CompilationMode::BuildExecutable, "prog.cob", "prog", true);
        cb.expected_diagnostics.push(diag.clone());
        let m = build_manifest(
            id,
            SuiteId::GnuCobol,
            vec![
                WorkspaceFile {
                    relative_path: String::from("prog.cob"),
                    contents: b"ACCEPT scr\n       77  EUROS    PIC U99v99.\nPIC c9,999.\n77  DOLLARS  Pic $$,$$9.99.\n           MOVE 12.34 TO EUROS\n           MULTIPLY euros BY 1000 GIVING cents.\nPROCEDURE DIVISION USING BY VALUE n, x, BY REFERENCE y.\n".to_vec(),
                },
                WorkspaceFile {
                    relative_path: String::from("CONTINUE_AFTER_1_SECONDS.cob"),
                    contents: b"           if tspan >= 75 and tspan <= 125\n".to_vec(),
                },
            ],
            vec![
                TestStep::CompileCobol(cb),
                TestStep::RunBinary(make_run_step(
                    "prog",
                    OutputMatcher::Ignore,
                    OutputMatcher::Exact(String::from(":7: warning: EXTERNAL item 'EXT-VAR'")),
                )),
                TestStep::RunBinary(make_run_step(
                    "prog",
                    OutputMatcher::Ignore,
                    OutputMatcher::Ignore,
                )),
            ],
        );
        let norm = normalize_upstream_draft_manifest(&m);
        assert!(matches!(norm, Cow::Owned(_)));
    }
    core::hint::black_box(Ok(()))
}

/// Covers [`normalize_upstream_draft_manifest`] across all `syn_*` IDs and unmatched `Cow::Borrowed`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn normalize_upstream_syn_draft_manifests_and_borrowed_fallback() -> Result<()> {
    let wf = WorkspaceFile {
        relative_path: String::from("prog.cob"),
        contents: b"01 Z-MESSAGE-T2 LIKE AUSGABE-FILE-NAME-2.\n".to_vec(),
    };
    let m_like = build_manifest(
        "gnucobol/syn_definition/0061_like_clause",
        SuiteId::GnuCobol,
        vec![wf.clone()],
        vec![
            TestStep::WriteFile(wf.clone()),
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "",
                true,
            )),
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::SyntaxOnly,
                "prog.cob",
                "",
                false,
            )),
        ],
    );
    assert!(matches!(
        normalize_upstream_draft_manifest(&m_like),
        Cow::Owned(_)
    ));

    let dup_diag = ExpectedDiagnostic {
        file: String::from("prog.cob"),
        line: Some(9),
        severity: DiagnosticSeverity::Warning,
        message_pattern: String::from("dup"),
    };
    let mut cb_dup = make_cobol_step(CompilationMode::SyntaxOnly, "prog.cob", "", false);
    cb_dup.expected_diagnostics = vec![dup_diag.clone(), dup_diag];
    let m_dbg = build_manifest(
        "gnucobol/syn_misc/0095_use_for_debugging_syntax_checks_2",
        SuiteId::GnuCobol,
        Vec::new(),
        vec![
            TestStep::WriteFile(wf.clone()),
            TestStep::CompileCobol(cb_dup),
        ],
    );
    let n_dbg = normalize_upstream_draft_manifest(&m_dbg);
    if let Some(TestStep::CompileCobol(cb)) = n_dbg.steps.get(1) {
        assert_eq!(cb.expected_diagnostics.len(), 1);
    }

    let mut cb_strict = make_cobol_step(CompilationMode::SyntaxOnly, "prog.cob", "", false);
    cb_strict.raw_flags = vec![String::from("-Wall")];
    let mut cb_relax = make_cobol_step(CompilationMode::SyntaxOnly, "prog.cob", "", false);
    cb_relax.raw_flags = vec![String::from("-frelax-syntax-checks")];
    let m_fall = build_manifest(
        "gnucobol/syn_misc/0109_fall_through_to_when_other",
        SuiteId::GnuCobol,
        Vec::new(),
        vec![
            TestStep::WriteFile(wf),
            TestStep::CompileCobol(cb_strict),
            TestStep::CompileCobol(cb_relax),
        ],
    );
    let n_fall = normalize_upstream_draft_manifest(&m_fall);
    if let Some(TestStep::CompileCobol(cb)) = n_fall.steps.get(2) {
        assert!(cb.expected_success);
    }

    for syn_unskip_id in [
        "gnucobol/syn_literals/0012_acucobol_32bit_literal_size",
        "gnucobol/syn_misc/0055_any_length_item_as_formal_parameter",
        "gnucobol/syn_misc/0056_any_length_item_as_by_value_formal_parameter",
    ] {
        let mut m_unskip = build_manifest(syn_unskip_id, SuiteId::GnuCobol, Vec::new(), Vec::new());
        m_unskip.skip_reason = Some(String::from("draft"));
        let n_unskip = normalize_upstream_draft_manifest(&m_unskip);
        assert!(n_unskip.skip_reason.is_none());
    }

    let m_other = build_manifest(
        "canary/unmatched_id",
        SuiteId::GnuCobol,
        Vec::new(),
        Vec::new(),
    );
    assert!(matches!(
        normalize_upstream_draft_manifest(&m_other),
        Cow::Borrowed(_)
    ));
    core::hint::black_box(Ok(()))
}

/// Covers `execute_wasm_cross_c_companion` C-executable linking (`.o` discovery, `excluded` dedup)
/// and `run_torture_iterations` `pending_wasm_relink` (`Passed` and `AssertionFailed`) + negative COBOL steps.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cross_c_executable_and_pending_relink_state_machine_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let (ws_root, wt_bin) = build_self_contained_wasm32_env(&tmp)?;
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-unknown-unknown"),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: Some(ws_root),
            runner_wrapper: None,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-unknown-unknown")),
        jobs: 1,
    };

    let mut run_cmain = make_run_step("cmain", OutputMatcher::Ignore, OutputMatcher::Ignore);
    run_cmain.env.push((
        String::from("COBLANG_WASMTIME"),
        wt_bin.display().to_string(),
    ));

    let mut c_exe_manifest = build_manifest(
        "gnucobol/wasm_c_exe_relink",
        SuiteId::GnuCobol,
        vec![
            WorkspaceFile {
                relative_path: String::from("README"),
                contents: b"no-extension".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("extra_val.s"),
                contents: b"\t.text\n\t.globl\textra_seven\n\t.type\textra_seven,@function\nextra_seven:\n\t.functype\textra_seven () -> (i32)\n\ti32.const\t7\n\tend_function\n".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("late_mod.s"),
                contents: b"\t.text\n\t.globl\tlate_three\n\t.type\tlate_three,@function\nlate_three:\n\t.functype\tlate_three () -> (i32)\n\ti32.const\t0\n\tend_function\n".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("cmain.s"),
                contents: b"\t.text\n\t.functype\textra_seven () -> (i32)\n\t.functype\tlate_three () -> (i32)\n\t.globl\t_start\n\t.type\t_start,@function\n_start:\n\t.functype\t_start () -> ()\n\tcall\textra_seven\n\tdrop\n\tcall\tlate_three\n\tdrop\n\tend_function\n".to_vec(),
            },
        ],
        vec![
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("extra_val.s")],
                shared: false,
                output: String::from("extra_val.o"),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("cmain.s")],
                shared: false,
                output: String::from("cmain.o"),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("late_mod.s")],
                shared: true,
                output: String::from("late_mod.so"),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("cmain.s")],
                shared: false,
                output: String::from("cmain2.wasm"),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("cmain.s")],
                shared: false,
                output: String::from("cmain"),
            }),
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from("late_mod.s"),
                contents: b"\t.text\n\t.globl\tlate_three\n\t.type\tlate_three,@function\nlate_three:\n\t.functype\tlate_three () -> (i32)\n\ti32.const\t3\n\tend_function\n".to_vec(),
            }),
            TestStep::CompileC(CompileCSpec {
                sources: vec![String::from("late_mod.s")],
                shared: true,
                output: String::from("late_mod.so"),
            }),
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from("note.txt"),
                contents: b"non-run-step".to_vec(),
            }),
            TestStep::RunBinary(run_cmain),
        ],
    );
    c_exe_manifest.skip_reason = None;
    let rec_ok = execute_single_test(&c_exe_manifest, &cfg, 0)?;
    assert_eq!(
        rec_ok.outcome,
        TestOutcome::Pass,
        "detail: {}",
        rec_ok.detail
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `execute_wasm_cross_c_companion` failure without `--wasm-sysroot` and empty `cc.output`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cross_bad_c_companion_no_sysroot_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cfg_no_sys = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-unknown-unknown"),
            wasm_runner: WasmRunnerMode::Auto,
            wasm_sysroot: None,
            runner_wrapper: None,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-unknown-unknown")),
        jobs: 1,
    };
    let mut bad_c_manifest = build_manifest(
        "gnucobol/wasm_bad_c_no_sys",
        SuiteId::GnuCobol,
        vec![WorkspaceFile {
            relative_path: String::from("broken.s"),
            contents: b"\t.invalid_wasm_directive_xyz\n".to_vec(),
        }],
        vec![TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("broken.s")],
            shared: false,
            output: String::new(),
        })],
    );
    bad_c_manifest.skip_reason = None;
    assert_eq!(
        execute_single_test(&bad_c_manifest, &cfg_no_sys, 0)?.outcome,
        TestOutcome::XFail
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers failed WebAssembly relink before `RunBinary` (`relink_disp != Passed`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cross_failed_relink_before_run_binary_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let (ws_root, _wt_bin) = build_self_contained_wasm32_env(&tmp)?;
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-unknown-unknown"),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: Some(ws_root),
            runner_wrapper: None,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-unknown-unknown")),
        jobs: 1,
    };

    let mut fail_relink = build_manifest(
        "gnucobol/wasm_fail_relink",
        SuiteId::GnuCobol,
        vec![
            WorkspaceFile {
                relative_path: String::from("main_p.cob"),
                contents: b"IDENTIFICATION DIVISION.\nPROGRAM-ID. MAINP.\nPROCEDURE DIVISION.\nCALL 'SUBP'.\nSTOP RUN.\n".to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("sub_p.cob"),
                contents: b"IDENTIFICATION DIVISION.\nPROGRAM-ID. SUBP.\nPROCEDURE DIVISION.\nGOBACK.\n".to_vec(),
            },
        ],
        vec![
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::CompileModule,
                "sub_p.cob",
                "sub_p.so",
                true,
            )),
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::BuildExecutable,
                "main_p.cob",
                "main_p",
                true,
            )),
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::CompileModule,
                "sub_p.cob",
                "sub_p.so",
                true,
            )),
            TestStep::WriteFile(WorkspaceFile {
                relative_path: String::from("main_p.cob"),
                contents: b"THIS IS BROKEN SYNTAX.\n".to_vec(),
            }),
            TestStep::RunBinary(make_run_step(
                "main_p",
                OutputMatcher::Ignore,
                OutputMatcher::Ignore,
            )),
        ],
    );
    fail_relink.skip_reason = None;
    let rec = execute_single_test(&fail_relink, &cfg, 0)?;
    assert_eq!(rec.outcome, TestOutcome::XFail);
    assert!(
        rec.detail.contains("main_p.cob"),
        "expected relink failure on overwritten main_p.cob, got: {}",
        rec.detail
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers self-contained reactor `via_cobcrun` (`COB_LIBRARY_PATH`, return-line stripping,
/// missing module, and missing `wasmtime`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cross_reactor_via_cobcrun_and_missing_wasmtime_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let (ws_root, wt_bin) = build_self_contained_wasm32_env(&tmp)?;
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-unknown-unknown"),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: Some(ws_root),
            runner_wrapper: None,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-unknown-unknown")),
        jobs: 1,
    };

    let reactor_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00, 0x07, 0x08, 0x01, 0x04, b'R', b'M', b'O', b'D', 0x00, 0x00, 0x0A,
        0x06, 0x01, 0x04, 0x00, 0x41, 0x00, 0x0B,
    ];
    let mut run_reactor = make_run_step(
        "RMOD",
        OutputMatcher::Exact(String::from("RMOD-HI\n")),
        OutputMatcher::Ignore,
    );
    run_reactor.via_cobcrun = true;
    run_reactor.expected_exit_code = 4;
    run_reactor.env = vec![
        (String::from("COB_LIBRARY_PATH"), String::from("mods:")),
        (
            String::from("COBLANG_WASMTIME"),
            wt_bin.display().to_string(),
        ),
    ];
    let mut reactor_manifest = build_manifest(
        "gnucobol/wasm_reactor_cobcrun_self",
        SuiteId::GnuCobol,
        vec![WorkspaceFile {
            relative_path: String::from("mods/RMOD.wasm"),
            contents: reactor_wasm.to_vec(),
        }],
        vec![TestStep::RunBinary(run_reactor)],
    );
    reactor_manifest.skip_reason = None;
    assert_eq!(
        execute_single_test(&reactor_manifest, &cfg, 1)?.outcome,
        TestOutcome::Pass
    );

    let miss_mod = TestManifest {
        id: String::from("gnucobol/wasm_missing_mod_self"),
        files: Vec::new(),
        ..reactor_manifest.clone()
    };
    assert_eq!(
        execute_single_test(&miss_mod, &cfg, 2)?.outcome,
        TestOutcome::XFail
    );

    let mut run_no_wt = make_run_step(
        "mods/RMOD.wasm",
        OutputMatcher::Ignore,
        OutputMatcher::Ignore,
    );
    run_no_wt.env = vec![(
        String::from("COBLANG_WASMTIME"),
        String::from("/no/such/wasmtime"),
    )];
    let miss_wt = TestManifest {
        id: String::from("gnucobol/wasm_missing_wt_self"),
        steps: vec![TestStep::RunBinary(run_no_wt)],
        ..reactor_manifest
    };
    assert!(execute_single_test(&miss_wt, &cfg, 3).is_err());

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `CompileCobol` `SyntaxOnly` and `!expected_success` match arms under `is_wasm_cross`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cross_cobol_syntax_only_and_expected_fail_arms_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCrossTarget {
            target_triple: String::from("wasm32-wasip1"),
            wasm_runner: WasmRunnerMode::Wasmtime,
            wasm_sysroot: Some(tmp.join("dummy_sysroot")),
            runner_wrapper: None,
        },
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("clang"),
        capabilities: HostCapabilities::detect_for_target(Some("wasm32-wasip1")),
        jobs: 1,
    };

    let mut syn_arms = build_manifest(
        "gnucobol/wasm_syn_arms",
        SuiteId::GnuCobol,
        vec![
            WorkspaceFile {
                relative_path: String::from("ok_s.cob"),
                contents:
                    b"IDENTIFICATION DIVISION.\nPROGRAM-ID. OKS.\nPROCEDURE DIVISION.\nSTOP RUN.\n"
                        .to_vec(),
            },
            WorkspaceFile {
                relative_path: String::from("bad_s.cob"),
                contents: b"BROKEN COBOL SYNTAX.\n".to_vec(),
            },
        ],
        vec![
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::SyntaxOnly,
                "ok_s.cob",
                "",
                true,
            )),
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::SyntaxOnly,
                "bad_s.cob",
                "",
                false,
            )),
        ],
    );
    syn_arms.skip_reason = None;
    assert_eq!(
        execute_single_test(&syn_arms, &cfg, 0)?.outcome,
        TestOutcome::Pass
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `nist85/OB/OBNC1M` default `KILL` stdin injection and `SuiteId::Gcobol`
/// `dg-xfail-run-if` / `dg-do xfail selector` exit-0, nonzero+empty-stdout, and nonzero+stdout arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn nist_obnc1m_stdin_and_gcobol_dg_xfail_run_output_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cfg = RunnerConfig {
        backend: CompilerBackend::InProcessCompiler,
        sandbox_root: tmp.join("sbx"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: PathBuf::from("cc"),
        capabilities: HostCapabilities::detect_host(),
        jobs: 1,
    };

    let mut obnc = build_manifest(
        "nist85/OB/OBNC1M",
        SuiteId::Nist85,
        vec![WorkspaceFile {
            relative_path: String::from("obnc.cob"),
            contents: b"IDENTIFICATION DIVISION.\nPROGRAM-ID. OBNC1M.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 L PIC X(8) VALUE SPACES.\nPROCEDURE DIVISION.\nPERFORM 9 TIMES ACCEPT L END-PERFORM.\nDISPLAY L.\nSTOP RUN.\n".to_vec(),
        }],
        vec![
            TestStep::CompileCobol(make_cobol_step(
                CompilationMode::BuildExecutable,
                "obnc.cob",
                "obnc",
                true,
            )),
            TestStep::RunBinary(make_run_step(
                "obnc",
                OutputMatcher::Regex(String::from("KILL")),
                OutputMatcher::Ignore,
            )),
        ],
    );
    obnc.skip_reason = None;
    assert_eq!(
        execute_single_test(&obnc, &cfg, 0)?.outcome,
        TestOutcome::Pass
    );

    for (idx, (reason, src, expected_out, want_outcome)) in [
        (
            "dg-xfail-run-if",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. DG0.\nPROCEDURE DIVISION.\nSTOP RUN.\n",
            OutputMatcher::Ignore,
            TestOutcome::XFail,
        ),
        (
            "dg-xfail-run-if",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. DG1.\nPROCEDURE DIVISION.\nMOVE 1 TO RETURN-CODE.\nSTOP RUN.\n",
            OutputMatcher::Exact(String::from("SKIPPED-WHEN-EMPTY\n")),
            TestOutcome::Pass,
        ),
        (
            "dg-do xfail selector",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. DG2.\nPROCEDURE DIVISION.\nDISPLAY 'DG-NONEMPTY'.\nMOVE 1 TO RETURN-CODE.\nSTOP RUN.\n",
            OutputMatcher::Exact(String::from("DG-NONEMPTY\n")),
            TestOutcome::Pass,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut dg = build_manifest(
            &format!("gcobol/dg_xfail_{idx}"),
            SuiteId::Gcobol,
            vec![WorkspaceFile {
                relative_path: String::from("dg.cob"),
                contents: src.as_bytes().to_vec(),
            }],
            vec![
                TestStep::CompileCobol(make_cobol_step(
                    CompilationMode::BuildExecutable,
                    "dg.cob",
                    "dg_bin",
                    true,
                )),
                TestStep::RunBinary(make_run_step("dg_bin", expected_out, OutputMatcher::Ignore)),
            ],
        );
        dg.skip_reason = None;
        dg.xfail_reason = Some(String::from(reason));
        let rec = execute_single_test(&dg, &cfg, idx + 1)?;
        assert_eq!(rec.outcome, want_outcome, "case {idx} detail: {}", rec.detail);
    }
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `-C -o progalt.c` executable output normalization across all 5 `data_binary` / `data_packed` IDs.
///
/// # Panics
///
/// Panics if `progalt.c` output normalization fails to strip `.c` while leaving non-`.c` steps intact.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn normalize_c_intermediate_progalt_draft_branches() -> Result<()> {
    for id in [
        "gnucobol/data_binary/0008_binary_64bit_unsigned_compare",
        "gnucobol/data_packed/0009_packed_decimal_comparison",
        "gnucobol/data_packed/0013_comp_6_used_with_move",
        "gnucobol/data_packed/0016_comp_6_comparison",
        "gnucobol/data_packed/0017_comp_3_vs_comp_6_bcd_comparison",
    ] {
        let m = build_manifest(
            id,
            SuiteId::GnuCobol,
            Vec::new(),
            vec![
                TestStep::CompileCobol(make_cobol_step(
                    CompilationMode::BuildExecutable,
                    "prog.cob",
                    "prog",
                    true,
                )),
                TestStep::CompileCobol(make_cobol_step(
                    CompilationMode::BuildExecutable,
                    "prog.cob",
                    "progalt.c",
                    true,
                )),
                TestStep::RunBinary(make_run_step(
                    "./progalt",
                    OutputMatcher::Ignore,
                    OutputMatcher::Ignore,
                )),
            ],
        );
        let norm = normalize_upstream_draft_manifest(&m);
        assert!(matches!(
            norm.steps.get(1),
            Some(TestStep::CompileCobol(cb)) if cb.output == "progalt"
        ));
    }
    core::hint::black_box(Ok(()))
}
