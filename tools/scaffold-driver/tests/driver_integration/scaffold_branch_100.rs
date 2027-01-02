//! Integration tests for `scaffold_branch_100` (scaffold branch 100).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{CobolExitCode, DriverFlavor, Result};
use coblang_scaffold_driver::pipeline::{
    resolve_wasi_c_sysroot_with_headers_from, synthesize_wasm_c_companion_registration_tail,
};
use coblang_scaffold_driver::{execute_compiler_driver_typed, parse_driver_args};

/// Monotonic counter for isolated temporary directories in this test binary.
static COV100_SEQ: AtomicU64 = AtomicU64::new(1);

/// Minimal free-format COBOL source program used for driver pipeline flag tests.
const MIN_COBOL_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. COV100.\n",
    "PROCEDURE DIVISION.\n",
    "    STOP RUN.\n",
);

/// Creates an isolated temporary directory for `scaffold_branch_100` tests.
///
/// # Errors
///
/// Propagates filesystem directory creation failures.
fn make_temp_dir() -> Result<PathBuf> {
    let id = COV100_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-scaf-100-{}-{id}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Converts a slice of `&str` literals into an owned `Vec<String>`.
///
/// # Arguments
///
/// * `items` - Borrowed CLI flag slice.
fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| String::from(*s)).collect()
}

/// Compiles a small deterministic `clang` stub executable at `bin_path` that logs arguments and
/// writes placeholder bytes to any `-o <output>` path.
///
/// # Arguments
///
/// * `scratch_dir` - Temporary directory for staging the `.rs` source.
/// * `bin_path` - Destination path for the compiled stub executable.
///
/// # Errors
///
/// Propagates I/O errors when writing source or invoking `rustc`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn build_fake_clang_stub(scratch_dir: &Path, bin_path: &Path) -> Result<()> {
    if let Some(parent) = bin_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let stub_rs = scratch_dir.join("fake_clang_stub.rs");
    let src = concat!(
        "fn main() {\n",
        "    let args: Vec<String> = std::env::args().skip(1).collect();\n",
        "    if let Ok(exe) = std::env::current_exe() {\n",
        "        let log_p = exe.with_extension(\"log\");\n",
        "        let prev = std::fs::read_to_string(&log_p).unwrap_or_default();\n",
        "        let _ = std::fs::write(&log_p, format!(\"{prev}{}\\n\", args.join(\" \")));\n",
        "    }\n",
        "    if args.iter().any(|a| a.contains(\"__nonexistent_cov_999.c\")) {\n",
        "        std::process::exit(1);\n",
        "    }\n",
        "    if let Some(pos) = args.iter().position(|a| a == \"-o\") {\n",
        "        if let Some(dst) = args.get(pos + 1) {\n",
        "            let _ = std::fs::write(dst, b\"FAKE_OBJ\");\n",
        "        }\n",
        "    }\n",
        "}\n",
    );
    fs::write(&stub_rs, src)?;
    let status = std::process::Command::new("rustc")
        .arg(&stub_rs)
        .arg("-o")
        .arg(bin_path)
        .status()?;
    assert!(status.success());
    Ok(())
}

/// Covers `sysroot_override`, `fuse_ld_override`, `--sysroot=` passthrough, `-fno-sanitize=`,
/// and multi-unit `-c -main` (`*cobol_idx == 0` false arm).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn parsed_sysroot_fuse_ld_and_multi_unit_force_main_branches() -> Result<()> {
    let p_some = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--sysroot=/opt/fake-sys", "-fuse-ld=lld", "a.cob"]),
    )?;
    assert_eq!(p_some.sysroot_override(), Some("/opt/fake-sys"));
    assert_eq!(p_some.fuse_ld_override(), Some("lld"));

    let p_empty = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--sysroot=   ", "-fuse-ld=   ", "a.cob"]),
    )?;
    assert_eq!(p_empty.sysroot_override(), None);
    assert_eq!(p_empty.fuse_ld_override(), None);

    let tmp = make_temp_dir()?;
    fs::write(tmp.join("u1.cob"), MIN_COBOL_SRC)?;
    fs::write(
        tmp.join("u2.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. SUB2.\nPROCEDURE DIVISION.\n    GOBACK.\n",
    )?;

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc_syn = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-fsyntax-only",
            "-free",
            "-fno-sanitize=address",
            "--sysroot=/opt/fake-sys",
            "u1.cob",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_syn, CobolExitCode::SUCCESS);

    let rc_multi_main = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["-c", "-free", "-main", "u1.cob", "u2.cob"]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_multi_main, CobolExitCode::SUCCESS);
    let obj_ext = if cfg!(windows) { "obj" } else { "o" };
    assert!(tmp.join(format!("u1.{obj_ext}")).is_file());
    assert!(tmp.join(format!("u2.{obj_ext}")).is_file());
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `apply_invocation_encoding` EBCDIC codepage presets and non-UTF-8/non-ASCII
/// `-finput-charset=` decoding in `decode_source_bytes_for_codepage`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn encoding_ebcdic_or_else_and_non_utf8_input_charset_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("enc.cob"), MIN_COBOL_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    for flag in [
        "-fexec-charset=ibm273",
        "-fexec-charset=ibm1140",
        "-finput-charset=iso-8859-1",
    ] {
        let rc = execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", "-free", flag, "enc.cob"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?;
        assert_eq!(rc, CobolExitCode::SUCCESS);
    }
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers all remaining lexer, parameter-classifier, nested-brace/paren, and filter branches in
/// [`synthesize_wasm_c_companion_registration_tail`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_c_companion_tail_lexer_and_signature_edge_branches() -> Result<()> {
    assert_eq!(
        synthesize_wasm_c_companion_registration_tail(
            "/* __coblang_ctor_shim */ int skipped(void) { return 0; }"
        ),
        ""
    );
    assert_eq!(
        synthesize_wasm_c_companion_registration_tail("#define EOF_MACRO_NO_NL 1"),
        ""
    );
    assert!(
        synthesize_wasm_c_companion_registration_tail(
            "int before_eof_comment(void) { return 1; } /* unclosed * star"
        )
        .contains("before_eof_comment\\t4")
    );
    assert!(
        synthesize_wasm_c_companion_registration_tail(
            "int before_eof_quote(void) { return 1; } const char *u = \"unclosed"
        )
        .contains("before_eof_quote\\t4")
    );

    let edge_c = concat!(
        "#define MULTI_LINE \\\n",
        "    100\n",
        "/* star * inside ** block */\n",
        "static const char *G_STR = \"esc \\\"quote\\\" ok\";\n",
        "static char G_ESC = '\\'';\n",
        "static char G_CH = 'z';\n",
        "() {}\n",
        "int 1bad_name(void) { return 0; }\n",
        "void __coblang_internal(void) {}\n",
        "kr_implicit(void) {}\n",
        "int arr_fn(char buf[8]) { return buf[0] / 2; }\n",
        "long long ll_fn(unsigned long long v) { return (long long)(v / 2); }\n",
        "int empty_params() { return 7; }\n",
        "int fp_nested(int (*cb)(int, int), int z) { if (z) { return cb(z, 1); } return 0; }\n",
        "int odd_variadic(..., , ) { return 0; }\n",
        "int dup_fn(void) { return 1; }\n",
        "int dup_fn(void) { return 2; }\n",
    );
    let tail = synthesize_wasm_c_companion_registration_tail(edge_c);
    assert!(tail.contains("arr_fn\\t4"));
    assert!(tail.contains("ll_fn\\t4"));
    assert!(tail.contains("__INT64_TYPE__ _p0"));
    assert!(tail.contains("empty_params\\t4"));
    assert!(tail.contains("fp_nested\\t4"));
    assert!(tail.contains("odd_variadic\\t4"));
    assert_eq!(tail.matches("\"dup_fn\\t4\"").count(), 1);
    assert!(!tail.contains("1bad_name"));
    assert!(!tail.contains("__coblang_internal"));
    assert!(!tail.contains("kr_implicit"));
    core::hint::black_box(Ok(()))
}

/// Covers [`resolve_wasi_c_sysroot_with_headers_from`] with `current_exe = None` and bare-filename
/// missing `.c` input (`c_path.parent()` empty + `maybe_write_augmented_wasm_c_companion` `Err` path).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasi_sysroot_none_exe_and_bare_wasm_c_companion_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let fake_clang = tmp.join(if cfg!(windows) {
        "fake_clang.exe"
    } else {
        "fake_clang"
    });
    build_fake_clang_stub(&tmp, &fake_clang)?;

    let parsed = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--wasm-sysroot=no_such_sysroot", "a.cob"]),
    )?;
    let _ignored = resolve_wasi_c_sysroot_with_headers_from(&parsed, &tmp, &|_| None, None);

    let abs_sys_flag = format!(
        "--wasm-sysroot={}",
        tmp.join("abs_no_such_sysroot").display()
    );
    let parsed_abs = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", &abs_sys_flag, "a.cob"]),
    )?;
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers_from(&parsed_abs, &tmp, &|_| None, None),
        None
    );

    let fake_root = tmp.join("anc_test");
    let fake_exe = fake_root.join("bin").join("coblang");
    fs::create_dir_all(fake_root.join("wasm-sysroot").join("include"))?;
    fs::write(
        fake_root
            .join("wasm-sysroot")
            .join("include")
            .join("signal.h"),
        "/* signal.h */\n",
    )?;
    let found = resolve_wasi_c_sysroot_with_headers_from(&parsed, &tmp, &|_| None, Some(&fake_exe));
    assert_eq!(found, Some(fake_root.join("wasm-sysroot")));

    let non_utf8_c = tmp.join("latin1_comment.c");
    fs::write(
        &non_utf8_c,
        b"/* \xFF non-utf8 comment */\nint latin1_fn(void) { return 0; }\n",
    )?;
    let env_vars = vec![(
        String::from("COBLANG_CLANG"),
        fake_clang.display().to_string(),
    )];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc_non_utf8 = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target=wasm32-unknown-unknown",
            "-o",
            "latin1_comment.o",
            "latin1_comment.c",
        ]),
        &env_vars,
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_non_utf8, CobolExitCode::SUCCESS);
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers Unix `compile_c_companion_object` LLVM-clang selection (`sanitizers`, `LtoMode::Thin`,
/// `LtoMode::Fat`, `--target=`, `--sysroot=`, `-pthread`, and `env_lookup` `.map`/`.or_else`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(not(windows))]
#[test]
fn unix_c_companion_llvm_clang_sanitizers_lto_and_target_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let fake_sdk = tmp.join("fake_sdk");
    let fake_clang = fake_sdk.join("bin").join("clang");
    build_fake_clang_stub(&tmp, &fake_clang)?;
    let log_file = fake_clang.with_extension("log");
    fs::write(tmp.join("helper.c"), "int helper_fn(void) { return 42; }\n")?;

    // Omit `COBLANG_CLANG` so `env_lookup("COBLANG_CLANG")` hits `.or_else(...)` while
    // `env_lookup("WASI_SDK_PATH")` hits `.rfind` + `.map(...)` and selects `fake_sdk/bin/clang`.
    let env_sdk = vec![(
        String::from("WASI_SDK_PATH"),
        fake_sdk.display().to_string(),
    )];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for flags in [
        &[
            "-c",
            "-fsanitize=address,undefined",
            "-flto=thin",
            "-pthread",
            "--sysroot=/opt/fake-sys",
            "helper.c",
            "-o",
            "h_asan_ubsan.o",
        ][..],
        &[
            "-c",
            "-fsanitize=address",
            "-flto",
            "helper.c",
            "-o",
            "h_asan.o",
        ][..],
        &["-c", "-fsanitize=undefined", "helper.c", "-o", "h_ubsan.o"][..],
        &[
            "-c",
            "--target=x86_64-unknown-linux-gnu",
            "--sysroot=/opt/fake-sys",
            "helper.c",
            "-o",
            "h_cross.o",
        ][..],
    ] {
        let rc = execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(flags),
            &env_sdk,
            &tmp,
            &mut out,
            &mut err,
        )?;
        assert_eq!(rc, CobolExitCode::SUCCESS);
    }

    let logged = fs::read_to_string(&log_file)?;
    assert!(logged.contains("-fsanitize=address,undefined"));
    assert!(logged.contains("-fsanitize=address"));
    assert!(logged.contains("-fsanitize=undefined"));
    assert!(logged.contains("-flto=thin"));
    assert!(logged.contains("-flto "));
    assert!(logged.contains("-pthread"));
    assert!(logged.contains("--sysroot=/opt/fake-sys"));
    assert!(logged.contains("--target=x86_64-unknown-linux-gnu"));
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `stage_c_companion_input` `--save-temps` (`Ok` and `Err` directory creation) and
/// `link_compiled_objects` LLVM-clang selection across sanitizer, LTO, and `--target=` arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(not(windows))]
#[test]
fn unix_c_companion_save_temps_and_link_llvm_clang_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    let fake_sdk = tmp.join("fake_sdk");
    let fake_clang = fake_sdk.join("bin").join("clang");
    build_fake_clang_stub(&tmp, &fake_clang)?;
    let log_file = fake_clang.with_extension("log");
    fs::write(tmp.join("comp.c"), "int main(void) { return 0; }\n")?;

    let env_sdk = vec![(
        String::from("WASI_SDK_PATH"),
        fake_sdk.display().to_string(),
    )];
    let (mut out, mut err) = (Vec::new(), Vec::new());

    for flags in [
        &[
            "-x",
            "--save-temps=saved_objs",
            "-fsanitize=address",
            "comp.c",
            "-o",
            "app_san",
        ][..],
        &["-x", "-flto=thin", "comp.c", "-o", "app_lto"][..],
        &[
            "-x",
            "--target=x86_64-unknown-linux-gnu",
            "--sysroot=/opt/fake-sys",
            "-fuse-ld=lld",
            "comp.c",
            "-o",
            "app_cross",
        ][..],
    ] {
        let rc = execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(flags),
            &env_sdk,
            &tmp,
            &mut out,
            &mut err,
        )?;
        assert_eq!(rc, CobolExitCode::SUCCESS);
    }
    assert!(tmp.join("saved_objs").join("comp.o").is_file());
    let link_logged = fs::read_to_string(&log_file)?;
    assert!(link_logged.contains("-fuse-ld=lld"));

    // Trigger `create_dir_all(&st_dir)?` `Err` branch when `--save-temps=` points under a file.
    fs::write(tmp.join("not_a_dir"), b"file")?;
    let err_st = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-x",
            "--save-temps=not_a_dir/sub",
            "-fsanitize=address",
            "comp.c",
            "-o",
            "app_fail",
        ]),
        &env_sdk,
        &tmp,
        &mut out,
        &mut err,
    );
    assert!(err_st.is_err());
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers [`coblang_scaffold_driver::pipeline::resolve_unix_cross_cc`] and
/// [`coblang_scaffold_driver::pipeline::wrap_command_with_runner_wrapper`] across all branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cross_isa_cc_resolution_and_runner_wrapper_branches() -> Result<()> {
    use coblang_common::LtoMode;
    use coblang_scaffold_driver::pipeline::{
        resolve_unix_cross_cc, wrap_command_with_runner_wrapper,
    };

    assert_eq!(
        resolve_unix_cross_cc(None, false, LtoMode::Disabled, &|_| None).bin,
        PathBuf::from("cc")
    );
    assert_eq!(
        resolve_unix_cross_cc(None, true, LtoMode::Disabled, &|k| {
            (k == "COBLANG_CLANG").then(|| String::from("/opt/clang"))
        })
        .bin,
        PathBuf::from("/opt/clang")
    );
    assert_eq!(
        resolve_unix_cross_cc(None, false, LtoMode::Thin, &|k| {
            (k == "COBLANG_CLANG").then(|| String::from("/opt/clang"))
        })
        .bin,
        PathBuf::from("/opt/clang")
    );
    let gcc_cc = resolve_unix_cross_cc(
        Some("s390x-unknown-linux-gnu"),
        false,
        LtoMode::Thin,
        &|k| (k == "COBLANG_TARGET_CC").then(|| String::from("s390x-linux-gnu-gcc")),
    );
    assert_eq!(gcc_cc.bin, PathBuf::from("s390x-linux-gnu-gcc"));
    assert_eq!(gcc_cc.clang_target, None);
    assert_eq!(gcc_cc.effective_lto, LtoMode::Disabled);

    let clang_cc = resolve_unix_cross_cc(Some("x86_64-apple-darwin"), false, LtoMode::Fat, &|k| {
        (k == "COBLANG_TARGET_CC").then(|| String::from("/usr/bin/clang-20"))
    });
    assert_eq!(
        clang_cc.clang_target,
        Some(String::from("x86_64-apple-darwin"))
    );
    assert_eq!(clang_cc.effective_lto, LtoMode::Fat);
    assert_eq!(
        resolve_unix_cross_cc(
            Some("riscv64gc-unknown-linux-gnu"),
            false,
            LtoMode::Disabled,
            &|k| (k == "COBLANG_TARGET_CC").then(|| String::from("   ")),
        )
        .clang_target,
        Some(String::from("riscv64-unknown-linux-gnu"))
    );

    let gbin = Path::new("./guest");
    let gargs = svec(&["a1"]);
    assert_eq!(
        wrap_command_with_runner_wrapper(None, gbin, &gargs),
        (gbin.to_path_buf(), gargs.clone(), None)
    );
    assert_eq!(
        wrap_command_with_runner_wrapper(Some("   "), gbin, &gargs),
        (gbin.to_path_buf(), gargs.clone(), None)
    );
    assert_eq!(
        wrap_command_with_runner_wrapper(Some("qemu-s390x -L /usr/s390x"), gbin, &gargs).2,
        Some(String::from("/usr/s390x"))
    );
    assert_eq!(
        wrap_command_with_runner_wrapper(Some("qemu-s390x -L"), gbin, &gargs).2,
        None
    );
    assert_eq!(
        wrap_command_with_runner_wrapper(Some("qemu-s390x -L/usr/ppc64 -cpu max"), gbin, &gargs).2,
        Some(String::from("/usr/ppc64"))
    );
    core::hint::black_box(Ok(()))
}

/// Covers out-of-process `COBLANG_TARGET_COBCRUN_SESSION` and `COBLANG_RUNNER_WRAPPER` execution
/// across `execute_cobcrun_driver` and `-j` `run_compiled_job`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary setup or compilation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_isa_session_delegation_and_wrapped_job_branches() -> Result<()> {
    use coblang_scaffold_driver::execute_cobcrun_driver;

    let tmp = make_temp_dir()?;
    fs::write(tmp.join("libcoblang_rt.so"), b"stub")?;
    let exe_sfx = std::env::consts::EXE_SUFFIX;
    let wrap_rs = tmp.join("wrap_stub.rs");
    let wrap_sh = tmp.join(format!("wrap_stub{exe_sfx}"));
    fs::write(
        &wrap_rs,
        concat!(
            "fn main() {\n",
            "    let args: Vec<String> = std::env::args().skip(3).collect();\n",
            "    if let Some((prog, rest)) = args.split_first() {\n",
            "        if let Ok(st) = std::process::Command::new(prog).args(rest).status() {\n",
            "            std::process::exit(st.code().unwrap_or(1));\n",
            "        }\n",
            "    }\n",
            "    std::process::exit(1);\n",
            "}\n",
        ),
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&wrap_rs)
            .arg("-o")
            .arg(&wrap_sh)
            .status()?
            .success()
    );
    let sess_rs = tmp.join("sess_stub.rs");
    let sess_sh = tmp.join(format!("sess_stub{exe_sfx}"));
    fs::write(
        &sess_rs,
        "fn main() { print!(\"SESS_OUT\"); std::process::exit(7); }\n",
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&sess_rs)
            .arg("-o")
            .arg(&sess_sh)
            .status()?
            .success()
    );

    let env_ok = vec![
        (
            String::from("COBLANG_RT_LIB_DIR"),
            tmp.display().to_string(),
        ),
        (
            String::from("COBLANG_TARGET_COBCRUN_SESSION"),
            sess_sh.display().to_string(),
        ),
        (
            String::from("COBLANG_RUNNER_WRAPPER"),
            format!("{} -L /tmp", wrap_sh.display()),
        ),
        (String::from("LD_LIBRARY_PATH"), String::from("/existing")),
    ];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_cobcrun_driver(&svec(&["PROG"]), &env_ok, &tmp, &mut out, &mut err),
        7
    );
    assert_eq!(String::from_utf8_lossy(&out), "SESS_OUT");

    let env_bad = vec![
        (
            String::from("COBLANG_RT_LIB_DIR"),
            tmp.display().to_string(),
        ),
        (
            String::from("COBLANG_TARGET_COBCRUN_SESSION"),
            tmp.join("missing_sess_bin").display().to_string(),
        ),
    ];
    let (mut out2, mut err2) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_cobcrun_driver(&svec(&["PROG"]), &env_bad, &tmp, &mut out2, &mut err2),
        1
    );
    assert!(String::from_utf8_lossy(&err2).contains("libcob: error:"));

    fs::write(
        tmp.join("job.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. JOBP.\n       PROCEDURE DIVISION.\n           DISPLAY 'JOB_OK'.\n           STOP RUN.\n",
    )?;
    let job_env = vec![(
        String::from("COBLANG_RUNNER_WRAPPER"),
        format!("{} -L /tmp", wrap_sh.display()),
    )];
    let (mut jout, mut jerr) = (Vec::new(), Vec::new());
    let jrc = execute_compiler_driver_typed(
        DriverFlavor::Cobc,
        &svec(&["-x", "-j", "job.cob"]),
        &job_env,
        &tmp,
        &mut jout,
        &mut jerr,
    )?;
    assert_eq!(jrc, CobolExitCode::SUCCESS);
    assert!(String::from_utf8_lossy(&jout).contains("JOB_OK"));

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies `execute_cobcrun_driver` resolves `bin/coblang_rt.dll` when `COBLANG_RT_LIB_DIR` points at `<sdk>/lib`.
///
/// # Errors
///
/// Returns `CoblangError` if temporary directory setup or stub compilation fails.
///
/// # Panics
///
/// Panics if `execute_cobcrun_driver` fails to resolve the split SDK runtime DSO directory.
#[test]
fn split_windows_sdk_cobcrun_runtime_dso_resolution() -> Result<()> {
    use coblang_scaffold_driver::execute_cobcrun_driver;

    let tmp = make_temp_dir()?;
    let sess_rs = tmp.join("sess_stub.rs");
    let sess_sh = tmp.join(format!("sess_stub{}", std::env::consts::EXE_SUFFIX));
    fs::write(
        &sess_rs,
        "fn main() { print!(\"SESS_OUT\"); std::process::exit(7); }\n",
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&sess_rs)
            .arg("-o")
            .arg(&sess_sh)
            .status()?
            .success()
    );
    let split_sdk = tmp.join("split_win_sdk");
    fs::create_dir_all(split_sdk.join("bin"))?;
    fs::create_dir_all(split_sdk.join("lib"))?;
    fs::write(split_sdk.join("bin").join("coblang_rt.dll"), b"MZ")?;
    fs::write(split_sdk.join("lib").join("coblang_rt.dll.lib"), b"IMPLIB")?;
    let split_env = vec![
        (
            String::from("COBLANG_RT_LIB_DIR"),
            split_sdk.join("lib").display().to_string(),
        ),
        (
            String::from("COBLANG_TARGET_COBCRUN_SESSION"),
            sess_sh.display().to_string(),
        ),
    ];
    let (mut split_out, mut split_err) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["PROG"]),
            &split_env,
            &tmp,
            &mut split_out,
            &mut split_err,
        ),
        7
    );
    assert_eq!(String::from_utf8_lossy(&split_out), "SESS_OUT");
    fs::remove_dir_all(&tmp)?;
    Ok(())
}
