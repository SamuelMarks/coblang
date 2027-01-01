//! Integration tests for `msvc_driver_suite` (msvc driver suite).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{
    CobolExitCode, DebugInfoFormat, DriverFlavor, LtoMode, Result, RuntimeLinkStrategy,
    TargetCpuSpec, TargetObjectFormat,
};
use coblang_scaffold_driver::parse_driver_args;
use coblang_scaffold_driver::pipeline::{
    build_msvc_cl_companion_args, format_portable_ctor_shim_c_source, is_prebuilt_link_input,
    prepend_dir_to_search_path, resolve_runtime_link_strategy,
};
use coblang_scaffold_driver::{LinkBindingMode, execute_compiler_driver_typed};

/// Monotonic counter for isolated temporary test directories.
static DRV_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates a unique temporary directory for driver tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_temp_dir() -> Result<PathBuf> {
    let id = DRV_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-msvc-drv-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Converts string slices into `Vec<String>` CLI arguments.
///
/// # Arguments
///
/// * `raw` - Borrowed CLI flag slice.
fn svec(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|s| String::from(*s)).collect()
}

/// Covers `--target=`, `-gdwarf`/`-gcodeview`/`-g0`, `-march=`/`-mcpu=`, `-flto*`, and `-fuse-ld=*` parsing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn parsed_driver_invocation_msvc_target_debug_cpu_and_lto_flags() -> Result<()> {
    let p1 = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target=x86_64-pc-windows-msvc",
            "-g",
            "-march=native",
            "-flto=thin",
            "-static",
            "-fuse-ld=lld",
            "prog.cob",
        ]),
    )?;
    assert_eq!(p1.target_triple_override(), Some("x86_64-pc-windows-msvc"));
    assert_eq!(
        p1.resolve_debug_info_format(TargetObjectFormat::Coff),
        DebugInfoFormat::CodeViewPdb
    );
    assert_eq!(p1.resolve_target_cpu_spec(), TargetCpuSpec::NativeHost);
    assert_eq!(p1.resolve_lto_mode(), LtoMode::Thin);
    assert!(p1.prefer_lld_linker());
    assert_eq!(
        resolve_runtime_link_strategy(&p1),
        RuntimeLinkStrategy::CrossLangThinLto
    );

    let p2 = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-c",
            "-gcodeview",
            "-gdwarf",
            "-g0",
            "-gdwarf",
            "-mcpu=x86-64-v3",
            "-flto",
            "-fno-lto",
            "-flto=full",
            "-static",
            "-fuse-ld=link",
            "prog.cob",
        ]),
    )?;
    assert_eq!(p2.target_triple_override(), None);
    assert_eq!(
        p2.resolve_debug_info_format(TargetObjectFormat::Coff),
        DebugInfoFormat::DwarfV4
    );
    assert_eq!(
        p2.resolve_target_cpu_spec(),
        TargetCpuSpec::ExplicitCpu(String::from("x86-64-v3"))
    );
    assert_eq!(p2.resolve_lto_mode(), LtoMode::Fat);
    assert!(!p2.prefer_lld_linker());
    assert_eq!(p2.link_binding, LinkBindingMode::ForceStaticAll);
    assert_eq!(
        resolve_runtime_link_strategy(&p2),
        RuntimeLinkStrategy::StaticRuntime
    );

    let p3 = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "-gcodeview", "prog.cob"]),
    )?;
    assert_eq!(
        p3.resolve_debug_info_format(TargetObjectFormat::Elf),
        DebugInfoFormat::CodeViewPdb
    );
    assert_eq!(
        p3.resolve_target_cpu_spec(),
        TargetCpuSpec::BaselineForTriple
    );

    let p_d4 = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "-gdwarf-5", "-gdwarf-4", "prog.cob"]),
    )?;
    assert_eq!(
        p_d4.resolve_debug_info_format(TargetObjectFormat::Coff),
        DebugInfoFormat::DwarfV4
    );
    let p_d5 = parse_driver_args(DriverFlavor::Cobc, &svec(&["-c", "-gdwarf-5", "prog.cob"]))?;
    assert_eq!(
        p_d5.resolve_debug_info_format(TargetObjectFormat::Elf),
        DebugInfoFormat::DwarfV5
    );
    assert_eq!(
        resolve_runtime_link_strategy(&p3),
        RuntimeLinkStrategy::DynamicRuntime
    );
    Ok(())
}

/// Covers `is_prebuilt_link_input`, `build_msvc_cl_companion_args`, `format_portable_ctor_shim_c_source`, and `prepend_dir_to_search_path`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn msvc_cl_companion_args_ctor_shim_and_path_helpers() -> Result<()> {
    for ext_in in ["a.o", "a.OBJ", "a.a", "a.lib", "a.so", "a.dylib", "a.DLL"] {
        assert!(is_prebuilt_link_input(ext_in));
    }
    assert!(!is_prebuilt_link_input("a.cob"));
    assert!(!is_prebuilt_link_input("noext"));

    assert_eq!(
        prepend_dir_to_search_path(Path::new("C:/rt"), Some("C:/win"), ';'),
        "C:/rt;C:/win"
    );
    assert_eq!(
        prepend_dir_to_search_path(Path::new("C:/rt"), Some(""), ';'),
        "C:/rt"
    );
    assert_eq!(
        prepend_dir_to_search_path(Path::new("/rt"), None, ':'),
        "/rt"
    );

    let p_dbg = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-c",
            "-g",
            "-Iinc",
            "-A",
            "-DFOO=1 -Iextra /W3 -Wall",
            "comp.c",
        ]),
    )?;
    let cl_dbg = build_msvc_cl_companion_args(
        Path::new("comp.c"),
        Path::new("comp.obj"),
        &p_dbg,
        Path::new("C:/work"),
        &[PathBuf::from("C:/sdk/ucrt")],
    );
    assert!(cl_dbg.iter().any(|a| a == "/Od"));
    assert!(cl_dbg.iter().any(|a| a == "/Z7"));
    assert!(cl_dbg.iter().any(|a| a == "/DFOO=1"));
    assert!(cl_dbg.iter().any(|a| a == "/Iextra"));
    assert!(cl_dbg.iter().any(|a| a == "/W3"));
    assert!(cl_dbg.iter().any(|a| a == "/IC:/sdk/ucrt"));

    let p_opt = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-c", "-O2", "-A", "-bogus-gnu-flag", "comp.c"]),
    )?;
    let cl_opt = build_msvc_cl_companion_args(
        Path::new("comp.c"),
        Path::new("comp.obj"),
        &p_opt,
        Path::new("C:/work"),
        &[],
    );
    assert!(cl_opt.iter().any(|a| a == "/O2"));
    assert!(cl_opt.iter().any(|a| a == "/FI__coblang_invalid_cflag__.h"));
    assert!(!cl_opt.iter().any(|a| a == "/Z7"));

    let shim_c = format_portable_ctor_shim_c_source(
        true,
        &[(String::from("p.cob"), 12)],
        Some("my_fh"),
        coblang_scaffold_driver::pipeline::ImplicitInitRegistration::Enabled,
    );
    assert!(shim_c.contains(".CRT$XCU"));
    assert!(shim_c.contains("/include:__coblang_ctor_ptr"));
    assert!(shim_c.contains("SetConsoleCtrlHandler"));
    assert!(shim_c.contains("my_fh"));
    assert!(shim_c.contains("coblang_rt_set_implicit_init(1)"));
    assert_eq!(
        coblang_scaffold_driver::cli_features::strip_win32_verbatim_prefix("//?/C:/work/p.cob"),
        "C:/work/p.cob"
    );
    assert_eq!(
        coblang_scaffold_driver::cli_features::strip_win32_verbatim_prefix("/work/p.cob"),
        "/work/p.cob"
    );
    Ok(())
}

/// Clean-room COBOL source fixture exercising `SIGNED-LONG` (`LLP64`) and 15-digit `COMP-3` (`i128` fast-decimal) emission.
const WINPROG_COBOL_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. WINPROG.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 WS-LONG SIGNED-LONG VALUE 42.\n",
    "01 WS-BAL  PIC S9(13)V99 COMP-3 VALUE 100000.00.\n",
    "01 WS-FEE  PIC S9(13)V99 COMP-3 VALUE 0.\n",
    "PROCEDURE DIVISION.\n",
    "    ADD 1 TO WS-LONG.\n",
    "    COMPUTE WS-FEE ROUNDED = WS-BAL * 0.0005.\n",
    "    DISPLAY \"MSVC_DRIVER_OK\".\n",
    "    STOP RUN 0.\n",
);

/// Links and executes `winprog.cob` natively on Windows MSVC (`-x -g` `.pdb` and `-x -free -j`).
///
/// # Arguments
///
/// * `dir` - Temporary sandbox directory containing `winprog.cob`.
///
/// # Errors
///
/// Propagates driver compilation or I/O errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(windows)]
fn verify_native_windows_msvc_link_and_job_exec(dir: &Path) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let host_env = [
        (
            String::from("PATH"),
            std::env::var("PATH").unwrap_or_default(),
        ),
        (String::from("TMP"), dir.display().to_string()),
        (String::from("COBLANG_TEST_MARKER"), String::from("1")),
    ];
    let dbg_exe_code = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["-x", "-g", "-o", "winprog_dbg.exe", "winprog.cob"]),
        &host_env,
        dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(dbg_exe_code, CobolExitCode::SUCCESS);
    assert!(dir.join("winprog_dbg.pdb").is_file());

    out.clear();
    let job_exe_code = execute_compiler_driver_typed(
        DriverFlavor::Cobc,
        &svec(&["-x", "-free", "-j", "-o", "winprog_job.exe", "winprog.cob"]),
        &host_env,
        dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(job_exe_code, CobolExitCode::SUCCESS);
    assert!(String::from_utf8_lossy(&out).contains("MSVC_DRIVER_OK"));

    // Default `-x` executable output without `-o` (`cleaned_out.is_none() && primary_in != "-"`).
    let default_exe_code = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["-x", "-free", "winprog.cob"]),
        &host_env,
        dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(default_exe_code, CobolExitCode::SUCCESS);
    assert!(dir.join("winprog.exe").is_file());

    verify_native_windows_msvc_c_call_and_errors(dir, &host_env)
}

/// Verifies companion C `CALL STATIC` auto-exports (`/OPT:REF`) and stdin `-x -` `a.out` branches on Windows MSVC.
///
/// # Arguments
///
/// * `dir` - Temporary sandbox directory containing `winprog.obj`.
/// * `host_env` - Ambient `(KEY, VALUE)` environment passed to the compiler driver.
///
/// # Errors
///
/// Propagates driver compilation or I/O errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(windows)]
fn verify_native_windows_msvc_c_call_and_errors(
    dir: &Path,
    host_env: &[(String, String)],
) -> Result<()> {
    use coblang_scaffold_driver::execute_compiler_driver_with_stdin;

    let mut out = Vec::new();
    let mut err = Vec::new();
    fs::write(
        dir.join("tiny_helper.c"),
        "int tiny_fn(void) { return 7; }\n",
    )?;
    fs::write(
        dir.join("call_c.cob"),
        concat!(
            "IDENTIFICATION DIVISION.\n",
            "PROGRAM-ID. CALLC.\n",
            "DATA DIVISION.\n",
            "WORKING-STORAGE SECTION.\n",
            "01 WS-RC  PIC S9(4) COMP-5 VALUE 0.\n",
            "01 WS-OUT PIC 9(4) VALUE 0.\n",
            "PROCEDURE DIVISION.\n",
            "    CALL STATIC \"tiny_fn\" RETURNING WS-RC.\n",
            "    MOVE WS-RC TO WS-OUT.\n",
            "    DISPLAY \"C_RC=\" WS-OUT.\n",
            "    STOP RUN 0.\n",
        ),
    )?;
    let call_c_code = execute_compiler_driver_typed(
        DriverFlavor::Cobc,
        &svec(&[
            "-x",
            "-free",
            "-O2",
            "--save-temps=saved_win_c",
            "-j",
            "-o",
            "call_c.exe",
            "call_c.cob",
            "tiny_helper.c",
        ]),
        host_env,
        dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(call_c_code, CobolExitCode::SUCCESS);
    assert!(String::from_utf8_lossy(&out).contains("C_RC=0007"));
    assert!(dir.join("saved_win_c").is_dir());

    assert_eq!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(&["-x", "-free", "-", "-o", "stdin_custom.exe"]),
            host_env,
            dir,
            &mut WINPROG_COBOL_SRC.as_bytes(),
            &mut out,
            &mut err,
        ),
        0
    );
    let stdin_blk_dir = dir.join("stdin_aout_blk");
    fs::create_dir_all(stdin_blk_dir.join("a.out"))?;
    assert_ne!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(&["-x", "-free", "-"]),
            host_env,
            &stdin_blk_dir,
            &mut WINPROG_COBOL_SRC.as_bytes(),
            &mut out,
            &mut err,
        ),
        0
    );

    verify_native_windows_msvc_asm_and_error_arms(dir, host_env)
}

/// Verifies native MC `.s` assembly compilation and negative assembly/save-temps/target/command errors on Windows MSVC.
///
/// # Arguments
///
/// * `dir` - Temporary sandbox directory containing `winprog.obj` and `tiny_helper.c`.
/// * `host_env` - Ambient `(KEY, VALUE)` environment passed to the compiler driver.
///
/// # Errors
///
/// Propagates driver compilation or I/O errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[cfg(windows)]
fn verify_native_windows_msvc_asm_and_error_arms(
    dir: &Path,
    host_env: &[(String, String)],
) -> Result<()> {
    use coblang_scaffold_driver::execute_compiler_driver;

    let mut out = Vec::new();
    let mut err = Vec::new();
    fs::write(dir.join("valid_win.s"), ".text\n")?;
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&["-c", "valid_win.s", "-o", "ok_win_asm.o"]),
            host_env,
            dir,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );

    fs::write(dir.join("file_blk_win"), b"x")?;
    fs::write(dir.join("bad_syntax_win.s"), "not_an_insn_xyz 1, 2, 3\n")?;
    fs::create_dir_all(dir.join("dir_win_asm.o").join("valid_win.o"))?;
    fs::write(dir.join("invalid_utf8_asm.s"), [0xFF_u8, 0xFE_u8])?;
    let overlong_define = format!("-DOVERLONG={}", "a".repeat(40_000));
    for failing_args in [
        svec(&["-c", "nonexistent_missing_asm.s"]),
        svec(&["-c", "invalid_utf8_asm.s"]),
        svec(&["-c", "bad_syntax_win.s", "-o", "bad_asm.o"]),
        svec(&["-c", "valid_win.s", "-o", "file_blk_win/sub/a.o"]),
        svec(&["-c", "valid_win.s", "-o", "dir_win_asm.o"]),
        svec(&[
            "-x",
            "--save-temps=file_blk_win/sub",
            "tiny_helper.c",
            "-o",
            "st_fail.exe",
        ]),
        svec(&["-c", "--target=i686-pc-windows-msvc", "tiny_helper.c"]),
        svec(&["-c", "-A", &overlong_define, "tiny_helper.c"]),
        svec(&[
            "-x",
            "--target=i686-pc-windows-msvc",
            "winprog.obj",
            "-o",
            "bad_arch.exe",
        ]),
        svec(&[
            "-x",
            "-lnonexistent_missing_lib_xyz",
            "winprog.obj",
            "-o",
            "bad_link.exe",
        ]),
    ] {
        let fail_status = execute_compiler_driver(
            DriverFlavor::Coblang,
            &failing_args,
            host_env,
            dir,
            &mut out,
            &mut err,
        );
        assert_ne!(fail_status, 0);
    }
    Ok(())
}

/// Cross-compiles a COBOL source to a Windows x64 COFF `.obj` (and `ThinLTO` bitcode `.obj`) via `--target=x86_64-pc-windows-msvc`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cross_target_windows_msvc_coff_and_thinlto_driver_e2e() -> Result<()> {
    let dir = make_temp_dir()?;
    fs::write(dir.join("winprog.cob"), WINPROG_COBOL_SRC)?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target=x86_64-pc-windows-msvc",
            "-g",
            "-O2",
            "-march=x86-64-v3",
            "winprog.cob",
        ]),
        &[],
        &dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(code, CobolExitCode::SUCCESS);
    let obj_bytes = fs::read(dir.join("winprog.obj"))?;
    assert_eq!(obj_bytes.get(..2), Some(&[0x64, 0x86][..]));
    assert!(obj_bytes.windows(8).any(|w| w == b".debug$S"));

    let lto_code = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target=aarch64-pc-windows-msvc",
            "-flto=thin",
            "-mcpu=generic",
            "-fuse-ld=lld",
            "-O2",
            "-o",
            "winprog_lto.obj",
            "winprog.cob",
        ]),
        &[],
        &dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(lto_code, CobolExitCode::SUCCESS);
    let lto_bytes = fs::read(dir.join("winprog_lto.obj"))?;
    assert_eq!(lto_bytes.get(..2), Some(&b"BC"[..]));

    let elf_code = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["-c", "--target=x86_64-unknown-linux-gnu", "winprog.cob"]),
        &[],
        &dir,
        &mut out,
        &mut err,
    )?;
    assert_eq!(elf_code, CobolExitCode::SUCCESS);
    assert!(dir.join("winprog.o").is_file());

    #[cfg(windows)]
    verify_native_windows_msvc_link_and_job_exec(&dir)?;

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
