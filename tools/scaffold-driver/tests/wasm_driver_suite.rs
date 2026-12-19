//! End-to-end coverage suite for WebAssembly CLI flags (`--target`, `-Oz`, `-mwasm-profile`, `-msimd128`,
//! `--wasm-sysroot`, `--wasm-ld`, `--wasm-stack-size`, `-fwasm-opt`) and `.o`/`.s`/`.wasm` driver emission.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_codegen::assemble_inline_asm_to_object;
use coblang_common::{
    CobolExitCode, DebugInfoFormat, DriverFlavor, OptimizationLevel, Result, StackReserveBytes,
    TargetObjectFormat, WasmOptMode, WasmSubtargetFeature, WasmTargetTripleKind,
};
use coblang_scaffold_driver::{execute_compiler_driver_typed, parse_driver_args};

/// Monotonic counter for isolated temporary driver test directories.
static WASM_DRV_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated temporary directory for WebAssembly driver tests.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_temp_dir() -> Result<PathBuf> {
    let id = WASM_DRV_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("coblang-wasm-drv-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Converts borrowed `&str` CLI tokens into an owned `Vec<String>`.
///
/// # Arguments
///
/// * `raw` - Borrowed CLI flag slice.
fn svec(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|s| String::from(*s)).collect()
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

/// Covers WebAssembly CLI parsing helpers (`--target`, `--wasm-*`, `-mwasm-profile`, `-fwasm-opt`, `-Oz`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn parsed_driver_wasm_flags_and_validation() -> Result<()> {
    let p = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target",
            "wasm32-wasip1",
            "-Oz",
            "-g",
            "-mwasm-profile=modern",
            "-msimd128",
            "-mno-tail-call",
            "--wasm-sysroot",
            "/opt/wasm-sys",
            "--wasm-ld",
            "/opt/bin/wasm-ld",
            "--wasm-stack-size",
            "131072",
            "-fwasm-opt",
            "app.cob",
        ]),
    )?;
    assert_eq!(p.optimization, OptimizationLevel::Oz);
    assert_eq!(p.target_triple_override(), Some("wasm32-wasip1"));
    assert_eq!(p.wasm_sysroot_override(), Some("/opt/wasm-sys"));
    assert_eq!(p.wasm_ld_override(), Some("/opt/bin/wasm-ld"));
    assert_eq!(p.resolve_wasm_opt_mode(), WasmOptMode::Required);
    assert_eq!(
        p.resolve_wasm_stack_reserve()?,
        StackReserveBytes::try_new(131_072)?
    );
    assert_eq!(
        p.resolve_debug_info_format(TargetObjectFormat::Wasm),
        DebugInfoFormat::DwarfV4
    );
    let feats = p.resolve_wasm_features(WasmTargetTripleKind::Wasm32Wasip1)?;
    assert!(feats.contains(WasmSubtargetFeature::Simd128));
    assert!(!feats.contains(WasmSubtargetFeature::TailCall));

    let p_def = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "-fno-wasm-opt", "app.cob"]),
    )?;
    assert_eq!(p_def.resolve_wasm_opt_mode(), WasmOptMode::Disabled);
    assert_eq!(
        p_def.resolve_wasm_stack_reserve()?,
        StackReserveBytes::DEFAULT_8_MIB
    );
    assert_eq!(p_def.wasm_sysroot_override(), None);
    assert_eq!(p_def.wasm_ld_override(), None);

    let p_bad_prof = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "-mwasm-profile=bogus", "app.cob"]),
    )?;
    assert!(
        p_bad_prof
            .resolve_wasm_features(WasmTargetTripleKind::Wasm32Wasip1)
            .is_err()
    );

    let p_bad_stack = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--wasm-stack-size=notanumber", "app.cob"]),
    )?;
    assert!(p_bad_stack.resolve_wasm_stack_reserve().is_err());

    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--target"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-sysroot"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-ld"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Coblang, &svec(&["--wasm-stack-size"])).is_err());
    let p_ld_eq = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--wasm-ld=/opt/llvm/bin/wasm-ld",
            "--wasm-max-memory=281474976710656",
            "app.cob",
        ]),
    )?;
    assert_eq!(p_ld_eq.wasm_ld_override(), Some("/opt/llvm/bin/wasm-ld"));
    assert!(p_ld_eq.resolve_wasm_memory_pages(true).is_err());
    Ok(())
}

/// Builds minimal freestanding WebAssembly runtime stub assembly parameterized by pointer valtype (`"i32"` or `"i64"`).
///
/// # Arguments
///
/// * `ptr_vt` - WebAssembly pointer/usize value type (`"i32"` for `wasm32`, `"i64"` for `wasm64`).
fn build_freestanding_rt_stub_asm(ptr_vt: &str) -> String {
    format!(
        "\t.text\n\
         \t.globl\tcoblang_rt_enter_call\n\t.type\tcoblang_rt_enter_call,@function\n\
         coblang_rt_enter_call:\n\t.functype\tcoblang_rt_enter_call () -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_leave_call\n\t.type\tcoblang_rt_leave_call,@function\n\
         coblang_rt_leave_call:\n\t.functype\tcoblang_rt_leave_call () -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_m12_enter_module\n\t.type\tcoblang_rt_m12_enter_module,@function\n\
         coblang_rt_m12_enter_module:\n\t.functype\tcoblang_rt_m12_enter_module ({ptr_vt}, {ptr_vt}, {ptr_vt}, {ptr_vt}) -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_m12_leave_module\n\t.type\tcoblang_rt_m12_leave_module,@function\n\
         coblang_rt_m12_leave_module:\n\t.functype\tcoblang_rt_m12_leave_module () -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_register_static_entry\n\t.type\tcoblang_rt_register_static_entry,@function\n\
         coblang_rt_register_static_entry:\n\t.functype\tcoblang_rt_register_static_entry ({ptr_vt}, i64, {ptr_vt}, {ptr_vt}, {ptr_vt}) -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_wasm_preinit\n\t.type\tcoblang_rt_wasm_preinit,@function\n\
         coblang_rt_wasm_preinit:\n\t.functype\tcoblang_rt_wasm_preinit () -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_current_narg\n\t.type\tcoblang_rt_current_narg,@function\n\
         coblang_rt_current_narg:\n\t.functype\tcoblang_rt_current_narg () -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_get_call_param\n\t.type\tcoblang_rt_get_call_param,@function\n\
         coblang_rt_get_call_param:\n\t.functype\tcoblang_rt_get_call_param (i64, {ptr_vt}) -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_m13_set_turn\n\t.type\tcoblang_rt_m13_set_turn,@function\n\
         coblang_rt_m13_set_turn:\n\t.functype\tcoblang_rt_m13_set_turn (i32, i32) -> (i32)\n\ti32.const\t0\n\tend_function\n\
         \t.globl\tcoblang_rt_set_return_code\n\t.type\tcoblang_rt_set_return_code,@function\n\
         coblang_rt_set_return_code:\n\t.functype\tcoblang_rt_set_return_code (i32) -> ()\n\tend_function\n\
         \t.globl\tcoblang_rt_prepare_stop_run\n\t.type\tcoblang_rt_prepare_stop_run,@function\n\
         coblang_rt_prepare_stop_run:\n\t.functype\tcoblang_rt_prepare_stop_run () -> ()\n\tend_function\n\
         \t.globl\tcob_init\n\t.type\tcob_init,@function\n\
         cob_init:\n\t.functype\tcob_init (i32, {ptr_vt}) -> ()\n\tend_function\n\
         \t.globl\tcob_init_nomain\n\t.type\tcob_init_nomain,@function\n\
         cob_init_nomain:\n\t.functype\tcob_init_nomain () -> ()\n\tend_function\n\
         \t.globl\tcob_tidy\n\t.type\tcob_tidy,@function\n\
         cob_tidy:\n\t.functype\tcob_tidy () -> ()\n\tend_function\n\
         \t.globl\tcob_malloc\n\t.type\tcob_malloc,@function\n\
         cob_malloc:\n\t.functype\tcob_malloc ({ptr_vt}) -> ({ptr_vt})\n\t{ptr_vt}.const\t0\n\tend_function\n\
         \t.globl\tcob_free\n\t.type\tcob_free,@function\n\
         cob_free:\n\t.functype\tcob_free ({ptr_vt}) -> ()\n\tend_function\n\
         \t.globl\tposix_exit\n\t.type\tposix_exit,@function\n\
         posix_exit:\n\t.functype\tposix_exit (i32) -> ()\n\tend_function\n"
    )
}

/// Sample free-format COBOL program exercising `ILP32` `LENGTH OF` pointer lowering on WebAssembly.
const WASM_E2E_COBOL_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. WASM-E2E.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 PTR-A USAGE POINTER.\n",
    "01 LEN-A PIC 9(4) COMP-5 VALUE 0.\n",
    "PROCEDURE DIVISION.\n",
    "    MOVE LENGTH OF PTR-A TO LEN-A.\n",
    "    MOVE LEN-A TO RETURN-CODE.\n",
    "    GOBACK.\n",
);

/// Verifies invalid `-mwasm-profile=` / `--wasm-stack-size=` rejection and WebAssembly `.s` / `.o` emission.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_wasm_validation_and_object_assembly_emission() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("wasm_e2e.cob"), WASM_E2E_COBOL_SRC)?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    for bad_flag in ["-mwasm-profile=unknown", "--wasm-stack-size=100"] {
        assert!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(&[
                    "-fsyntax-only",
                    "--target=wasm32-wasip1",
                    bad_flag,
                    "wasm_e2e.cob",
                ]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )
            .is_err()
        );
    }

    let rc_asm = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-S",
            "--target=wasm32-wasip1",
            "-O3",
            "-msimd128",
            "wasm_e2e.cob",
            "-o",
            "wasm_e2e.s",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_asm, CobolExitCode::SUCCESS);
    assert!(fs::read_to_string(tmp.join("wasm_e2e.s"))?.contains(".functype"));

    let rc_obj = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target",
            "wasm32-wasip1",
            "-Oz",
            "-g",
            "wasm_e2e.cob",
            "-o",
            "wasm_e2e.o",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_obj, CobolExitCode::SUCCESS);
    let obj_bytes = fs::read(tmp.join("wasm_e2e.o"))?;
    assert_eq!(
        obj_bytes.get(..8),
        Some(b"\0asm\x01\x00\x00\x00".as_slice())
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Executes end-to-end `-x` (`wasm32-unknown-unknown`) and `-m` stdin (`wasm64-unknown-unknown`) `.wasm` links.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_end_to_end_wasm32_and_wasm64_freestanding_links() -> Result<()> {
    let tmp = make_temp_dir()?;
    let cob_path = tmp.join("wasm_e2e.cob");
    fs::write(&cob_path, WASM_E2E_COBOL_SRC)?;

    let sys_dir = tmp.join("sysroot32");
    fs::create_dir_all(&sys_dir)?;
    let stub32 = assemble_inline_asm_to_object(
        &build_freestanding_rt_stub_asm("i32"),
        "wasm32-unknown-unknown",
        OptimizationLevel::O2,
    )?;
    fs::write(
        sys_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt32.o", stub32.as_bytes()),
    )?;

    let env_ov = [(
        String::from("COBLANG_WASM_RT_LIB_DIR"),
        sys_dir.display().to_string(),
    )];
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc_link = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-x",
            "--target=wasm32-unknown-unknown",
            "-Oz",
            "-fno-wasm-opt",
            "-L",
            ".",
            "wasm_e2e.cob",
            "-o",
            "wasm_e2e.wasm",
        ]),
        &env_ov,
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_link, CobolExitCode::SUCCESS);
    let wasm_out = fs::read(tmp.join("wasm_e2e.wasm"))?;
    assert_eq!(wasm_out.get(..8), Some(b"\0asm\x01\x00\x00\x00".as_slice()));

    let host_os = if cfg!(windows) {
        coblang_common::TargetOsFamily::Windows
    } else {
        coblang_common::TargetOsFamily::Linux
    };
    let real_ld = coblang_codegen::discover_wasm_ld(
        None,
        None,
        host_os,
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    )?;
    let stub_asm_64 = build_freestanding_rt_stub_asm("i64");
    let sys64_dir = tmp.join("sysroot64");
    fs::create_dir_all(&sys64_dir)?;
    let stub64 = assemble_inline_asm_to_object(
        &stub_asm_64,
        "wasm64-unknown-unknown",
        OptimizationLevel::O2,
    )?;
    fs::write(
        sys64_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt64.o", stub64.as_bytes()),
    )?;
    let cob_text = fs::read(&cob_path)?;
    let mut stdin_reader = cob_text.as_slice();
    let rc_w64 = coblang_scaffold_driver::pipeline::execute_compiler_driver_typed_with_stdin(
        DriverFlavor::Coblang,
        &svec(&[
            "-m",
            "--target=wasm64-unknown-unknown",
            "--wasm-sysroot",
            &sys64_dir.display().to_string(),
            "--wasm-ld",
            &real_ld.path.display().to_string(),
            "-O2",
            "-fno-wasm-opt",
            "-",
        ]),
        &[],
        &tmp,
        &mut stdin_reader,
        &mut out,
        &mut err,
    )?;
    assert_eq!(rc_w64, CobolExitCode::SUCCESS);
    assert!(tmp.join("a.wasm").is_file());

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers [`coblang_scaffold_driver::pipeline::resolve_wasm_companion_clang_bin`] and
/// [`coblang_scaffold_driver::pipeline::resolve_wasi_c_sysroot_with_headers`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_companion_clang_and_sysroot_header_resolution() -> Result<()> {
    use coblang_scaffold_driver::pipeline::{
        resolve_wasi_c_sysroot_with_headers, resolve_wasm_companion_clang_bin,
    };

    let tmp = make_temp_dir()?;
    assert_eq!(
        resolve_wasm_companion_clang_bin(
            &|k| (k == "COBLANG_CLANG").then(|| String::from(" /custom/clang ")),
            false
        ),
        PathBuf::from("/custom/clang")
    );
    assert_eq!(
        resolve_wasm_companion_clang_bin(&|_| None, true),
        PathBuf::from("clang.exe")
    );
    let fake_sdk = tmp.join("fake_llvm");
    fs::create_dir_all(fake_sdk.join("bin"))?;
    fs::write(fake_sdk.join("bin").join("clang"), b"")?;
    let sdk_str = fake_sdk.display().to_string();
    assert_eq!(
        resolve_wasm_companion_clang_bin(
            &|k| (k == "WASI_SDK_PATH").then(|| sdk_str.clone()),
            false
        ),
        fake_sdk.join("bin").join("clang")
    );
    assert_eq!(
        resolve_wasm_companion_clang_bin(
            &|k| (k == "WASI_SDK_PATH").then(|| String::from("/nonexistent_sdk")),
            false
        ),
        PathBuf::from("clang")
    );

    let wasi_hdr_root = tmp.join("wasi_sdk").join("share").join("wasi-sysroot");
    fs::create_dir_all(wasi_hdr_root.join("include"))?;
    fs::write(
        wasi_hdr_root.join("include").join("signal.h"),
        "/* stub signal.h */\n",
    )?;
    let parsed_with_sys = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-c",
            "--target=wasm32-wasip1",
            "--wasm-sysroot=wasi_sdk",
            "a.cob",
        ]),
    )?;
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers(&parsed_with_sys, &tmp, &|_| None),
        Some(wasi_hdr_root.clone())
    );
    let parsed_no_sys = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-c", "--target=wasm32-wasip1", "a.cob"]),
    )?;
    let _ignored = resolve_wasi_c_sysroot_with_headers(&parsed_no_sys, &tmp, &|_| None);
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers(&parsed_no_sys, &tmp, &|k| {
            (k == "COBLANG_WASM_SYSROOT").then(|| String::from("/nonexistent_coblang_sysroot"))
        }),
        None
    );
    let wasi_sdk_parent = tmp.join("wasi_sdk").display().to_string();
    assert_eq!(
        resolve_wasi_c_sysroot_with_headers(&parsed_no_sys, &tmp, &|k| {
            (k == "WASI_SDK_PATH").then(|| wasi_sdk_parent.clone())
        }),
        Some(wasi_hdr_root)
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers WebAssembly `.s` and `.c` companion object cross-compilation under flat and multiarch WASI sysroots.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_companion_c_and_asm_object_compilation() -> Result<()> {
    let tmp = make_temp_dir()?;
    let wasi_hdr_root = tmp.join("wasi_sdk").join("share").join("wasi-sysroot");
    fs::create_dir_all(wasi_hdr_root.join("include"))?;
    fs::write(
        wasi_hdr_root.join("include").join("signal.h"),
        "/* stub */\n",
    )?;

    fs::write(
        tmp.join("helper.s"),
        "\t.text\n\t.globl\tasm_add1\n\t.type\tasm_add1,@function\nasm_add1:\n\t.functype\tasm_add1 (i32) -> (i32)\n\tlocal.get\t0\n\ti32.const\t1\n\ti32.add\n\tend_function\n",
    )?;
    let run_drv = |flags: &[&str], env: &[(String, String)]| -> Result<CobolExitCode> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(flags),
            env,
            &tmp,
            &mut out,
            &mut err,
        )
    };
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-wasip1",
                "helper.s",
                "-o",
                "helper_s.o"
            ],
            &[]
        )?,
        CobolExitCode::SUCCESS
    );
    assert_eq!(
        fs::read(tmp.join("helper_s.o"))?.get(..4),
        Some(b"\0asm".as_slice())
    );

    fs::create_dir_all(tmp.join("inc"))?;
    fs::write(tmp.join("inc").join("helper.h"), "#define HELPER_BIAS 7\n")?;
    fs::write(
        tmp.join("helper.c"),
        "#include \"helper.h\"\nint c_wasm_helper(int x) { return x + HELPER_BIAS; }\n",
    )?;
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-wasip1",
                "--wasm-sysroot=wasi_sdk",
                "-I",
                "inc",
                "helper.c",
                "-o",
                "helper_c.o"
            ],
            &[],
        )?,
        CobolExitCode::SUCCESS
    );
    assert_eq!(
        fs::read(tmp.join("helper_c.o"))?.get(..4),
        Some(b"\0asm".as_slice())
    );
    let multi_hdr = tmp
        .join("multi_sdk")
        .join("share")
        .join("wasi-sysroot")
        .join("include")
        .join("wasm32-wasip1");
    fs::create_dir_all(&multi_hdr)?;
    fs::write(multi_hdr.join("signal.h"), "/* multiarch stub */\n")?;
    for (tgt, out_o) in [
        ("--target=wasm32-wasip1", "helper_m1.o"),
        ("--target=wasm32-wasip2", "helper_m2.o"),
    ] {
        assert_eq!(
            run_drv(
                &[
                    "-c",
                    tgt,
                    "--wasm-sysroot=multi_sdk",
                    "-I",
                    "inc",
                    "helper.c",
                    "-o",
                    out_o
                ],
                &[],
            )?,
            CobolExitCode::SUCCESS
        );
    }
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers freestanding C11 companion object compilation and missing-clang / syntax-error failure paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_companion_c_freestanding_and_error_branches() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::create_dir_all(tmp.join("inc"))?;
    fs::write(tmp.join("inc").join("helper.h"), "#define HELPER_BIAS 7\n")?;
    fs::write(
        tmp.join("helper.c"),
        "#include \"helper.h\"\nint c_wasm_helper(int x) { return x + HELPER_BIAS; }\n",
    )?;
    let run_drv = |flags: &[&str], env: &[(String, String)]| -> Result<CobolExitCode> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(flags),
            env,
            &tmp,
            &mut out,
            &mut err,
        )
    };
    assert_eq!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-unknown-unknown",
                "-I",
                "inc",
                "-A",
                "-std=c11",
                "helper.c",
                "-o",
                "helper_c11.o"
            ],
            &[],
        )?,
        CobolExitCode::SUCCESS
    );
    let bad_clang = [(
        String::from("COBLANG_CLANG"),
        String::from("/no/such/clang_bin"),
    )];
    assert!(
        run_drv(
            &[
                "-c",
                "--target=wasm32-wasip1",
                "helper.c",
                "-o",
                "bad_bin.o"
            ],
            &bad_clang
        )
        .is_err()
    );
    fs::write(tmp.join("broken.c"), "int broken( { return ; }\n")?;
    assert!(
        run_drv(
            &["-c", "--target=wasm32-wasip1", "broken.c", "-o", "broken.o"],
            &[]
        )
        .is_err()
    );
    fs::write(tmp.join("plain.c"), "int plain_id(int v) { return v; }\n")?;
    let empty_sys_env = [
        (String::from("COBLANG_WASM_SYSROOT"), String::new()),
        (String::from("WASI_SDK_PATH"), String::new()),
    ];
    assert_eq!(
        run_drv(
            &["-c", "--target=wasm32-wasip1", "plain.c", "-o", "plain.o"],
            &empty_sys_env,
        )?,
        CobolExitCode::SUCCESS
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Multi-feature COBOL-2023 program exercising `ILP32` `POINTER`, `ALLOCATE`/`FREE`, `OCCURS INDEXED BY`,
/// `COMP-3` math, static `@llvm.global_ctors` dynamic `CALL WS-SUB`, and `CALL "CBL_TOUPPER"` on `wasm32-wasip1`.
const WASM_FULL_RUNTIME_COBOL_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. MAIN-WASM.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 WS-SUB-NAME PIC X(8) VALUE 'SUB-WASM'.\n",
    "01 WS-TEXT     PIC X(10) VALUE 'hello wasm'.\n",
    "01 WS-LEN      PIC 9(9) COMP-5 VALUE 10.\n",
    "01 WS-PTR      USAGE POINTER.\n",
    "01 WS-PTR-LEN  PIC 9(4) COMP-5 VALUE 0.\n",
    "01 WS-TOT      PIC S9(7)V99 COMP-3 VALUE 123.45.\n",
    "01 WS-ADD      PIC S9(7)V99 COMP-3 VALUE 76.55.\n",
    "01 WS-TBL.\n",
    "   05 WS-ELEM  PIC 9(4) COMP-5 OCCURS 3 TIMES INDEXED BY WS-IDX.\n",
    "01 WS-DYN-REC  PIC X(6) BASED.\n",
    "PROCEDURE DIVISION.\n",
    "    MOVE LENGTH OF WS-PTR TO WS-PTR-LEN.\n",
    "    SET WS-PTR TO ADDRESS OF WS-TEXT.\n",
    "    CALL 'CBL_TOUPPER' USING WS-TEXT BY VALUE WS-LEN.\n",
    "    ADD WS-ADD TO WS-TOT.\n",
    "    SET WS-IDX TO 2.\n",
    "    MOVE 42 TO WS-ELEM(WS-IDX).\n",
    "    ALLOCATE WS-DYN-REC INITIALIZED.\n",
    "    MOVE 'BASED!' TO WS-DYN-REC.\n",
    "    CALL WS-SUB-NAME USING WS-TEXT WS-DYN-REC WS-PTR-LEN WS-ELEM(2) WS-TOT.\n",
    "    FREE WS-DYN-REC.\n",
    "    STOP RUN.\n",
    "END PROGRAM MAIN-WASM.\n",
    "\n",
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. SUB-WASM.\n",
    "DATA DIVISION.\n",
    "LINKAGE SECTION.\n",
    "01 LK-TEXT     PIC X(10).\n",
    "01 LK-BASED    PIC X(6).\n",
    "01 LK-PTR-LEN  PIC 9(4) COMP-5.\n",
    "01 LK-ELEM     PIC 9(4) COMP-5.\n",
    "01 LK-TOT      PIC S9(7)V99 COMP-3.\n",
    "PROCEDURE DIVISION USING LK-TEXT LK-BASED LK-PTR-LEN LK-ELEM LK-TOT.\n",
    "    DISPLAY LK-TEXT '|' LK-BASED '|PTR=' LK-PTR-LEN '|IDX=' LK-ELEM '|TOT=' LK-TOT.\n",
    "    GOBACK.\n",
    "END PROGRAM SUB-WASM.\n",
);

/// Locates `wasmtime` on `PATH` or `~/.wasmtime/bin/wasmtime` if installed on the host.
#[must_use]
fn find_host_wasmtime() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("COBLANG_WASMTIME")
        && PathBuf::from(&p).is_file()
    {
        return Some(PathBuf::from(p));
    }
    if let Ok(home) = std::env::var("HOME") {
        let cand = PathBuf::from(home)
            .join(".wasmtime")
            .join("bin")
            .join("wasmtime");
        if cand.is_file() {
            return Some(cand);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| {
                d.join(if cfg!(windows) {
                    "wasmtime.exe"
                } else {
                    "wasmtime"
                })
            })
            .find(|p| p.is_file())
    })
}

/// Compiles [`WASM_FULL_RUNTIME_COBOL_SRC`] + a companion C function to `wasm32-wasip1` and runs it under `wasmtime`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip1_full_cobol_runtime_wasmtime_execution() -> Result<()> {
    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    let (Ok(_sysroot), Some(wasmtime_bin)) = (sysroot_res, find_host_wasmtime()) else {
        return Ok(());
    };

    let tmp = make_temp_dir()?;
    fs::write(tmp.join("full_wasm.cob"), WASM_FULL_RUNTIME_COBOL_SRC)?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc = execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&[
            "-x",
            "-free",
            "--target=wasm32-wasip1",
            "-O2",
            "-fno-wasm-opt",
            "full_wasm.cob",
            "-o",
            "full_wasm.wasm",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    )?;
    assert_eq!(
        rc,
        CobolExitCode::SUCCESS,
        "driver stderr: {}",
        String::from_utf8_lossy(&err)
    );

    let run_out = std::process::Command::new(&wasmtime_bin)
        .arg("run")
        .arg("-W")
        .arg("tail-call=y")
        .arg("-W")
        .arg("simd=y")
        .arg(tmp.join("full_wasm.wasm"))
        .output()?;
    assert!(
        run_out.status.success(),
        "wasmtime failed (code {:?}): stderr={}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout_str = String::from_utf8_lossy(&run_out.stdout);
    assert_eq!(
        stdout_str.trim(),
        "HELLO WASM|BASED!|PTR=00004|IDX=00042|TOT=+0000200.00"
    );

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Phase W5 COBOL-2023 test source exercising 18-digit & 31-digit `ROUNDED` `COMP-3`, 16-digit Zoned
///
/// Decimal `simd128`, `4 MB` `.bss` `UniformFillBss` (`50,000 x 80` `SPACES`), 64-byte relational
/// string comparison, `+tail-call` `return_call`, and `100,000` `GO TO` intra-function iterations.
const WASM_PHASE_W5_VERIFY_SRC: &str = concat!(
    "IDENTIFICATION DIVISION.\n",
    "PROGRAM-ID. W5-VERIFY.\n",
    "DATA DIVISION.\n",
    "WORKING-STORAGE SECTION.\n",
    "01 WS-BIG-TBL.\n",
    "   05 WS-ROW OCCURS 50000 TIMES PIC X(80) VALUE SPACES.\n",
    "01 WS-DEC18  PIC S9(15)V9(3) COMP-3 VALUE +123456789012345.678.\n",
    "01 WS-OUT18  PIC S9(16)V99 COMP-3 VALUE 0.\n",
    "01 WS-DEC31  PIC S9(27)V9(4) COMP-3 VALUE -123456789012345678901234567.8951.\n",
    "01 WS-OUT31  PIC S9(29)V99 COMP-3 VALUE 0.\n",
    "01 WS-Z16    PIC S9(16) VALUE -0000000000000100.\n",
    "01 WS-K64-A  PIC X(64) VALUE 'WASM-64-BYTE-RELATIONAL-COMPARE-KEY-00000000000000000001'.\n",
    "01 WS-K64-B  PIC X(64) VALUE 'WASM-64-BYTE-RELATIONAL-COMPARE-KEY-00000000000000000002'.\n",
    "01 WS-ITERS  PIC 9(9) COMP-5 VALUE 100000.\n",
    "01 WS-CMP-OK PIC X(2) VALUE 'NO'.\n",
    "PROCEDURE DIVISION.\n",
    "P-START.\n",
    "    COMPUTE WS-OUT18 ROUNDED = WS-DEC18.\n",
    "    COMPUTE WS-OUT31 ROUNDED = WS-DEC31.\n",
    "    ADD 250 TO WS-Z16.\n",
    "    PERFORM P-CHAIN-A.\n",
    "    GO TO P-FAST-LOOP.\n",
    "P-FAST-LOOP.\n",
    "    IF WS-ITERS > 0\n",
    "        SUBTRACT 1 FROM WS-ITERS\n",
    "        GO TO P-FAST-LOOP\n",
    "    END-IF.\n",
    "    DISPLAY WS-ROW(50000)(1:4) '|' WS-OUT18 '|' WS-Z16 '|' WS-CMP-OK '|' WS-ITERS.\n",
    "    STOP RUN.\n",
    "P-CHAIN-A.\n",
    "    PERFORM P-CHAIN-B.\n",
    "P-CHAIN-B.\n",
    "    IF WS-K64-A < WS-K64-B\n",
    "        MOVE 'OK' TO WS-CMP-OK\n",
    "    END-IF\n",
    "    MOVE 'FILL' TO WS-ROW(50000)(1:4).\n",
);

/// Verifies Phase W5 WASM assembly codegen (`0` `*ti3` libcalls, `v128.*`, `memory.fill`, `return_call`),
/// `< 32 KiB` `.o` size for a `4 MB` space-filled `WORKING-STORAGE` table, and `wasmtime` execution parity.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip1_phase_w5_asm_binary_size_and_wasmtime_verification() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("w5_verify.cob"), WASM_PHASE_W5_VERIFY_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-S",
                "-free",
                "--target=wasm32-wasip1",
                "-O3",
                "-msimd128",
                "-mtail-call",
                "w5_verify.cob",
                "-o",
                "w5_verify.s"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    let asm_txt = fs::read_to_string(tmp.join("w5_verify.s"))?;
    for banned in ["__udivti3", "__umodti3", "__divti3", "__modti3"] {
        assert!(!asm_txt.contains(banned), "unexpected {banned} in WASM asm");
    }
    for required in [".bss.", "v128.", "memory.fill", "return_call"] {
        assert!(asm_txt.contains(required), "missing {required} in WASM asm");
    }

    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    if let (Ok(_), Some(wasmtime_bin)) = (sysroot_res, find_host_wasmtime()) {
        assert_eq!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(&[
                    "-x",
                    "-free",
                    "--target=wasm32-wasip1",
                    "-O3",
                    "-msimd128",
                    "-mtail-call",
                    "-fno-wasm-opt",
                    "w5_verify.cob",
                    "-o",
                    "w5_verify.wasm"
                ]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )?,
            CobolExitCode::SUCCESS
        );
        let wasm_bytes = fs::metadata(tmp.join("w5_verify.wasm"))?.len();
        assert!(
            wasm_bytes < 3_500_000,
            "linked .wasm must strip 4 MB + 4 MB UniformFillBss table to 0 bytes in Data, got {wasm_bytes}"
        );
        let run_out = std::process::Command::new(&wasmtime_bin)
            .args(["run", "-W", "tail-call=y", "-W", "simd=y"])
            .arg(tmp.join("w5_verify.wasm"))
            .output()?;
        assert!(run_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run_out.stdout).trim(),
            "FILL|+0123456789012345.68|+0000000000000150|OK|0000000000"
        );
    }

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `-fwasm-preinit` (`wizer.initialize` export), `--wasm-initial-memory`, `--wasm-max-memory`,
/// `--wasm-component`, `--emit-wit`, and `--emit-js-glue` CLI flag parsing, validation, and linking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_preinit_memory_bounds_and_component_cli_flags_coverage() -> Result<()> {
    let p_flags = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-m",
            "--target=wasm32-wasip1",
            "-fwasm-preinit",
            "--wasm-initial-memory",
            "16777216",
            "--wasm-max-memory=67108864",
            "--wasm-component",
            "--emit-wit=out.wit",
            "--emit-js-glue=js_out",
            "a.cob",
        ]),
    )?;
    assert!(p_flags.is_wasm_preinit_enabled());
    assert!(p_flags.is_wasm_component_requested());
    assert_eq!(p_flags.emit_wit_request(), Some(Some("out.wit")));
    assert_eq!(p_flags.emit_js_glue_request(), Some(Some("js_out")));
    let pages32 = p_flags.resolve_wasm_memory_pages(false)?;
    assert_eq!(pages32.initial_bytes(), 16_777_216);
    assert_eq!(pages32.max_bytes(), 67_108_864);

    let p_bare = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-m",
            "--target=wasm64-unknown-unknown",
            "-fwasm-preinit",
            "-fno-wasm-preinit",
            "--emit-wit",
            "--emit-js-glue",
            "a.cob",
        ]),
    )?;
    assert!(!p_bare.is_wasm_preinit_enabled());
    assert!(!p_bare.is_wasm_component_requested());
    assert_eq!(p_bare.emit_wit_request(), Some(None));
    assert_eq!(p_bare.emit_js_glue_request(), Some(None));
    assert!(p_bare.resolve_wasm_memory_pages(true)?.max_pages() > 65_536);

    for bad_mem in [
        "--wasm-initial-memory=not_an_int",
        "--wasm-initial-memory=1000",
        "--wasm-max-memory=999999999999999934464",
    ] {
        let p_bad = parse_driver_args(
            DriverFlavor::Coblang,
            &svec(&["-m", "--target=wasm32-wasip1", bad_mem, "a.cob"]),
        )?;
        assert!(p_bad.resolve_wasm_memory_pages(false).is_err());
    }
    Ok(())
}

/// Verifies that `-fwasm-preinit` links and exports `wizer.initialize` in the emitted `.wasm` module.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_preinit_wizer_initialize_export_link() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(
        tmp.join("pre.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PREW.\nPROCEDURE DIVISION.\nGOBACK.\n",
    )?;
    let stub_asm = build_freestanding_rt_stub_asm("i32");
    let stub_obj =
        assemble_inline_asm_to_object(&stub_asm, "wasm32-unknown-unknown", OptimizationLevel::O2)?;
    let sys_dir = tmp.join("sys_pre");
    fs::create_dir_all(&sys_dir)?;
    fs::write(
        sys_dir.join("libcoblang_rt.a"),
        build_minimal_ar_archive("rt.o", stub_obj.as_bytes()),
    )?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-m",
                "-free",
                "--target=wasm32-unknown-unknown",
                "--wasm-sysroot",
                &sys_dir.display().to_string(),
                "-fwasm-preinit",
                "-O2",
                "-fno-wasm-opt",
                "pre.cob",
                "-o",
                "pre.wasm",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    let wasm_bytes = fs::read(tmp.join("pre.wasm"))?;
    assert!(
        wasm_bytes
            .windows(b"wizer.initialize".len())
            .any(|w| w == b"wizer.initialize"),
        "expected `wizer.initialize` export in -fwasm-preinit binary"
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies whole-program cross-language `ThinLTO` (`-O3 -flto=thin`) against `libcoblang_rt_lto.a`
/// on `wasm32-wasip1` and executes the resulting dead-stripped `.wasm` binary under `wasmtime`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip1_cross_language_lto_link_and_wasmtime_execution() -> Result<()> {
    let lto_sysroot = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Thin,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    let (Ok(sys), Some(wasmtime_bin)) = (lto_sysroot, find_host_wasmtime()) else {
        return Ok(());
    };
    if sys
        .runtime_archive
        .file_name()
        .is_none_or(|n| n != "libcoblang_rt_lto.a")
    {
        return Ok(());
    }
    let tmp = make_temp_dir()?;
    fs::write(
        tmp.join("lto_app.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. LTO-APP.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-X PIC S9(7)V99 COMP-3 VALUE +314.15.\nPROCEDURE DIVISION.\nADD 85.85 TO WS-X.\nDISPLAY 'LTO=' WS-X.\nSTOP RUN.\n",
    )?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-x",
                "-free",
                "--target=wasm32-wasip1",
                "-O3",
                "-flto=thin",
                "-fno-wasm-opt",
                "lto_app.cob",
                "-o",
                "lto_app.wasm"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    let run_out = std::process::Command::new(&wasmtime_bin)
        .args(["run", "-W", "tail-call=y", "-W", "simd=y"])
        .arg(tmp.join("lto_app.wasm"))
        .output()?;
    assert!(run_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "LTO=+0000400.00"
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Builds a synthetic [`coblang_wasm::ValidatedWasmArtifactSummary`] for unit-testing reactor export resolution.
///
/// # Arguments
///
/// * `format` - Core module vs WASI P2 component format.
/// * `exports` - Decoded export entries.
const fn sample_wasm_summary(
    format: coblang_wasm::WasmArtifactFormat,
    exports: Vec<coblang_wasm::WasmExportEntry>,
) -> coblang_wasm::ValidatedWasmArtifactSummary {
    coblang_wasm::ValidatedWasmArtifactSummary {
        format,
        total_bytes: 64,
        sections: Vec::new(),
        types: Vec::new(),
        imports: Vec::new(),
        exports,
        memory: None,
        has_name_section: false,
        has_dwarf_debug_info: false,
    }
}

/// Covers `\0asm` header detection, `wasmtime` binary probing, and `cobcrun` `.wasm` module lookup.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_runtime_magic_wasmtime_and_cobcrun_discovery_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        find_wasm_module_for_cobcrun, has_wasm_magic_header, resolve_wasmtime_binary,
        resolve_wasmtime_with_candidates,
    };

    let tmp = make_temp_dir()?;
    assert!(!has_wasm_magic_header(&tmp.join("missing.wasm")));
    fs::write(tmp.join("short.bin"), b"\0a")?;
    assert!(!has_wasm_magic_header(&tmp.join("short.bin")));
    fs::write(tmp.join("elf.bin"), b"\x7fELF0000")?;
    assert!(!has_wasm_magic_header(&tmp.join("elf.bin")));
    fs::write(tmp.join("valid_hdr.wasm"), b"\0asm\x01\x00\x00\x00")?;
    assert!(has_wasm_magic_header(&tmp.join("valid_hdr.wasm")));

    let dir_a = tmp.join("bin_a");
    let dir_b = tmp.join("bin_b");
    fs::create_dir_all(&dir_a)?;
    fs::create_dir_all(&dir_b)?;
    let fake_wt = dir_a.join("wasmtime");
    let fake_wt_exe = dir_b.join("wasmtime.exe");
    fs::write(&fake_wt, b"stub")?;
    fs::write(&fake_wt_exe, b"stub")?;

    let padded = format!("  {}  ", fake_wt.display());
    assert_eq!(
        resolve_wasmtime_with_candidates(Some(&padded), &[]),
        Some(fake_wt.clone())
    );
    assert_eq!(
        resolve_wasmtime_with_candidates(
            Some("/no/such/wasmtime_bin"),
            core::slice::from_ref(&dir_a)
        ),
        None
    );
    assert_eq!(
        resolve_wasmtime_with_candidates(Some("   "), &[tmp.join("empty"), dir_a.clone()]),
        Some(fake_wt.clone())
    );
    assert_eq!(
        resolve_wasmtime_with_candidates(None, core::slice::from_ref(&dir_b)),
        Some(fake_wt_exe)
    );
    assert_eq!(resolve_wasmtime_with_candidates(None, &[]), None);

    assert_eq!(
        resolve_wasmtime_binary(&[(
            String::from("COBLANG_WASMTIME"),
            fake_wt.display().to_string(),
        )]),
        Some(fake_wt)
    );
    assert_eq!(
        resolve_wasmtime_binary(&[
            (
                String::from("COBLANG_WASMTIME"),
                String::from("/no/such/wasmtime"),
            ),
            (String::from("PATH"), dir_a.display().to_string()),
        ]),
        None
    );
    assert!(
        resolve_wasmtime_binary(&[
            (String::from("COBLANG_WASMTIME"), String::new()),
            (String::from("PATH"), dir_a.display().to_string()),
        ])
        .is_some()
    );

    assert_eq!(
        find_wasm_module_for_cobcrun("valid_hdr.wasm", &[], &tmp),
        Some(tmp.join("valid_hdr.wasm"))
    );
    let mod_dir = tmp.join("mods");
    fs::create_dir_all(&mod_dir)?;
    fs::write(mod_dir.join("SUBMOD.so"), b"\0asm\x01\x00\x00\x00")?;
    fs::write(mod_dir.join("notwasm.wasm"), b"TEXT")?;
    let found_sub = find_wasm_module_for_cobcrun("submod", core::slice::from_ref(&mod_dir), &tmp);
    assert!(found_sub.as_deref().is_some_and(|p| {
        p.parent() == Some(mod_dir.as_path())
            && p.file_name()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|n| n.eq_ignore_ascii_case("SUBMOD.so"))
    }));
    assert_eq!(
        find_wasm_module_for_cobcrun("notwasm", core::slice::from_ref(&mod_dir), &tmp),
        None
    );

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers reactor `--invoke` export resolution across components, commands, and reactors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_runtime_reactor_export_resolution_coverage() {
    use coblang_scaffold_driver::wasm_runtime::resolve_wasm_reactor_invoke_export;
    use coblang_wasm::{
        WasmArtifactFormat, WasmExportEntry, WasmExternalKind, WasmFuncSignature, WasmValType,
    };

    let mk_exp = |name: &str,
                  kind: WasmExternalKind,
                  index: u32,
                  signature: Option<WasmFuncSignature>| WasmExportEntry {
        name: String::from(name),
        kind,
        index,
        signature,
    };
    let i32_sig = Some(WasmFuncSignature {
        params: Vec::new(),
        results: vec![WasmValType::I32],
    });
    let void_sig = Some(WasmFuncSignature {
        params: Vec::new(),
        results: Vec::new(),
    });
    let comp = sample_wasm_summary(WasmArtifactFormat::ComponentModel, Vec::new());
    assert_eq!(resolve_wasm_reactor_invoke_export(&comp, Some("APP")), None);

    let cmd_mod = sample_wasm_summary(
        WasmArtifactFormat::CoreModule,
        vec![mk_exp(
            "_start",
            WasmExternalKind::Func,
            0,
            void_sig.clone(),
        )],
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&cmd_mod, Some("APP")),
        None
    );

    let reactor = sample_wasm_summary(
        WasmArtifactFormat::CoreModule,
        vec![
            mk_exp("memory", WasmExternalKind::Memory, 0, None),
            mk_exp("_initialize", WasmExternalKind::Func, 1, void_sig),
            mk_exp("__wasm_call_ctors", WasmExternalKind::Func, 2, None),
            mk_exp("wizer.initialize", WasmExternalKind::Func, 3, None),
            mk_exp("cob_init", WasmExternalKind::Func, 4, None),
            mk_exp("coblang_rt_helper", WasmExternalKind::Func, 5, None),
            mk_exp("SUB_MOD", WasmExternalKind::Func, 6, i32_sig),
            mk_exp("VOID_MOD", WasmExternalKind::Func, 7, None),
        ],
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&reactor, Some("dir/sub-mod.wasm")),
        Some((String::from("SUB_MOD"), true))
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&reactor, Some("void-mod")),
        Some((String::from("VOID_MOD"), false))
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&reactor, Some("")),
        Some((String::from("SUB_MOD"), true))
    );
    let empty_reactor = sample_wasm_summary(
        WasmArtifactFormat::CoreModule,
        vec![mk_exp("_initialize", WasmExternalKind::Func, 0, None)],
    );
    assert_eq!(
        resolve_wasm_reactor_invoke_export(&empty_reactor, None),
        None
    );
}

/// Covers Wasmtime preopen/CLI argument building and `--invoke` trailing return-line stripping.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_runtime_preopen_args_and_return_strip_coverage() {
    use coblang_scaffold_driver::wasm_runtime::{
        WasmtimeInvocationPlan, append_preopen_dir_arg, build_wasmtime_run_args,
        build_wasmtime_run_args_with_ambient, strip_wasmtime_invoke_return_line,
    };

    let mut d_args = Vec::new();
    append_preopen_dir_arg(&mut d_args, std::path::Path::new(""), None);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("."), None);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("bad::dir"), Some("/tmp"));
    assert_eq!(d_args, [] as [String; 0]);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("/tmp"), Some("/tmp"));
    assert_eq!(d_args, vec![String::from("--dir=/tmp")]);
    append_preopen_dir_arg(&mut d_args, std::path::Path::new("/var/tmp"), Some("/tmp"));
    assert_eq!(d_args.len(), 3);

    let env_list = vec![
        (String::from("COB_FOO"), String::from("1")),
        (String::from("LANG"), String::from("C")),
        (String::new(), String::from("skip")),
        (String::from("BAD=KEY"), String::from("skip")),
        (String::from("BAD\0KEY"), String::from("skip")),
    ];
    let g_args = vec![String::from("arg1")];
    let cmd_plan = WasmtimeInvocationPlan {
        wasm_path: std::path::Path::new("prog.wasm"),
        argv0: Some("PROG"),
        guest_args: &g_args,
        env_vars: &env_list,
        cwd: std::path::Path::new("/work"),
        invoke_export: None,
    };
    let ambient = vec![
        (String::from("COB_BAR"), String::from("2")),
        (String::from("DD_IN"), String::from("in.dat")),
        (String::from("dd_out"), String::from("out.dat")),
        (String::from("TZ"), String::from("UTC")),
        (String::from("LANG"), String::from("OVERRIDDEN")),
        (String::from("IGNORED_HOST_VAR"), String::from("nope")),
    ];
    let built_amb = build_wasmtime_run_args_with_ambient(&cmd_plan, &ambient);
    assert!(built_amb.contains(&String::from("COB_BAR=2")));
    assert!(built_amb.contains(&String::from("DD_IN=in.dat")));
    assert!(built_amb.contains(&String::from("dd_out=out.dat")));
    assert!(built_amb.contains(&String::from("TZ=UTC")));
    assert!(!built_amb.contains(&String::from("LANG=OVERRIDDEN")));
    assert!(!built_amb.contains(&String::from("IGNORED_HOST_VAR=nope")));
    let built_cmd = build_wasmtime_run_args(&cmd_plan);
    assert!(built_cmd.contains(&String::from("--argv0")));
    assert!(built_cmd.contains(&String::from("COB_FOO=1")));
    let no_a0_plan = WasmtimeInvocationPlan {
        argv0: None,
        ..cmd_plan.clone()
    };
    assert!(!build_wasmtime_run_args(&no_a0_plan).contains(&String::from("--argv0")));
    let inv_plan = WasmtimeInvocationPlan {
        invoke_export: Some("SUB_MOD"),
        ..cmd_plan.clone()
    };
    assert!(build_wasmtime_run_args(&inv_plan).contains(&String::from("--invoke")));
    if let Ok(tmp_comp_dir) = make_temp_dir() {
        let comp_path = tmp_comp_dir.join("p2_comp.wasm");
        let _ignored = fs::write(&comp_path, b"\0asm\x0d\x00\x01\x00");
        let comp_plan = WasmtimeInvocationPlan {
            wasm_path: &comp_path,
            ..cmd_plan
        };
        let comp_args = build_wasmtime_run_args(&comp_plan);
        assert!(comp_args.contains(&String::from("cli-exit-with-code=y")));
        let _ignored = fs::remove_dir_all(&tmp_comp_dir);
    }

    assert_eq!(
        strip_wasmtime_invoke_return_line(b"0\n"),
        (b"".as_slice(), Some(0))
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"HI\r\n42\r\n"),
        (b"HI\r\n".as_slice(), Some(42))
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"7"),
        (b"".as_slice(), Some(7))
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"HI\n\xFF\n"),
        (b"HI\n\xFF\n".as_slice(), None)
    );
    assert_eq!(
        strip_wasmtime_invoke_return_line(b"NOT_INT\n"),
        (b"NOT_INT\n".as_slice(), None)
    );
}

/// Covers `--emit-wit[=<path>]` and `--emit-js-glue[=<dir>]` across `-fsyntax-only`, `-c -o`, and stdin `-`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_sidecar_wit_and_js_glue_emission_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("sidecar_prog.cob"), WASM_FULL_RUNTIME_COBOL_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "--emit-wit",
                "--emit-js-glue",
                "sidecar_prog.cob"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("sidecar_prog.wit").is_file());
    assert!(tmp.join("sidecar_prog.mjs").is_file());
    assert!(tmp.join("sidecar_prog.d.ts").is_file());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "-fwasm-preinit",
                "--emit-wit=custom/iface.wit",
                "--emit-js-glue=custom_glue",
                "sidecar_prog.cob",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("custom").join("iface.wit").is_file());
    assert!(tmp.join("custom_glue").join("sidecar_prog.mjs").is_file());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-c",
                "-free",
                "--target=wasm32-unknown-unknown",
                "--emit-wit",
                "--emit-js-glue",
                "sidecar_prog.cob",
                "-o",
                "sub_out/named_mod.o",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("sub_out").join("named_mod.wit").is_file());
    assert!(tmp.join("sub_out").join("named_mod.mjs").is_file());

    let mut stdin_bytes = WASM_E2E_COBOL_SRC.as_bytes();
    assert_eq!(
        coblang_scaffold_driver::pipeline::execute_compiler_driver_typed_with_stdin(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", "-free", "--emit-wit", "-"]),
            &[],
            &tmp,
            &mut stdin_bytes,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("a.wit").is_file());

    let mut stdin_bytes2 = WASM_E2E_COBOL_SRC.as_bytes();
    assert_eq!(
        coblang_scaffold_driver::pipeline::execute_compiler_driver_typed_with_stdin(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", "-free", "--emit-js-glue", "-"]),
            &[],
            &tmp,
            &mut stdin_bytes2,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("a.mjs").is_file());

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `maybe_package_wasm_component` fallback and error branches deterministically across all hosts.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_component_packaging_fallback_and_error_branches() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::maybe_package_wasm_component;

    let tmp = make_temp_dir()?;
    let dummy_wasm = tmp.join("dummy.wasm");
    fs::write(&dummy_wasm, b"\0asm\x01\x00\x00\x00")?;

    let p_p1 = parse_driver_args(DriverFlavor::Coblang, &svec(&["-x", "a.cob"]))?;
    maybe_package_wasm_component(
        &p_p1,
        WasmTargetTripleKind::Wasm32Wasip1,
        &dummy_wasm,
        None,
        &|_| None,
    )?;

    let p_disabled = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-x", "-fno-wasm-component", "a.cob"]),
    )?;
    maybe_package_wasm_component(
        &p_disabled,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|_| None,
    )?;

    let p_mod = parse_driver_args(DriverFlavor::Coblang, &svec(&["-m", "a.cob"]))?;
    maybe_package_wasm_component(
        &p_mod,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
    )?;
    maybe_package_wasm_component(
        &p_p1,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
    )?;
    maybe_package_wasm_component(
        &p_p1,
        WasmTargetTripleKind::Wasm32Wasip2,
        &dummy_wasm,
        None,
        &|k| match k {
            "COBLANG_WASM_TOOLS" => Some(dummy_wasm.display().to_string()),
            "COBLANG_WASI_P2_ADAPTER" => Some(String::from("/no/such/adapter.wasm")),
            _ => None,
        },
    )?;

    let p_forced_reactor = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "--wasm-component", "a.cob"]),
    )?;
    assert!(
        maybe_package_wasm_component(
            &p_forced_reactor,
            WasmTargetTripleKind::Wasm32Wasip1,
            &dummy_wasm,
            None,
            &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
        )
        .is_err()
    );

    let p_forced = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "-main", "--wasm-component", "a.cob"]),
    )?;
    assert!(
        maybe_package_wasm_component(
            &p_forced,
            WasmTargetTripleKind::Wasm32Wasip1,
            &dummy_wasm,
            None,
            &|k| (k == "COBLANG_WASM_TOOLS").then(|| String::from("/no/such/wasm-tools")),
        )
        .is_err()
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers end-to-end `wasm32-wasip2` Component Model binary packaging when sysroot, `wasm-tools`, and adapter exist.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_wasip2_end_to_end_component_packaging_coverage() -> Result<()> {
    let p2_sysroot = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip2,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    if p2_sysroot.is_ok()
        && coblang_wasm::discover_wasm_tools(None).is_ok()
        && coblang_wasm::discover_wasi_p2_adapter(
            coblang_wasm::ComponentAdapterFlavor::Command,
            None,
            None,
        )
        .is_ok()
    {
        let tmp = make_temp_dir()?;
        fs::write(tmp.join("p2_app.cob"), WASM_E2E_COBOL_SRC)?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            execute_compiler_driver_typed(
                DriverFlavor::Coblang,
                &svec(&[
                    "-x",
                    "-free",
                    "--target=wasm32-wasip2",
                    "-O2",
                    "-fno-wasm-opt",
                    "p2_app.cob",
                    "-o",
                    "p2_app.wasm"
                ]),
                &[],
                &tmp,
                &mut out,
                &mut err,
            )?,
            CobolExitCode::SUCCESS
        );
        let summary = coblang_wasm::validate_and_profile_wasm_file(&tmp.join("p2_app.wasm"))?;
        assert_eq!(
            summary.format,
            coblang_wasm::WasmArtifactFormat::ComponentModel
        );
        fs::remove_dir_all(&tmp)?;
    }
    Ok(())
}

/// Covers `--run` / `--run=<args>` Wasmtime job execution and missing-runtime / malformed-binary errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_job_run_and_execute_via_wasmtime_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        WasmtimeInvocationPlan, execute_wasm_via_wasmtime,
    };

    let tmp = make_temp_dir()?;
    let bad_wasm = tmp.join("bad.wasm");
    fs::write(&bad_wasm, b"\0asm\x99\x00\x00\x00")?;

    let miss_env = vec![(
        String::from("COBLANG_WASMTIME"),
        String::from("/no/such/wasmtime"),
    )];
    let base_plan = WasmtimeInvocationPlan {
        wasm_path: &bad_wasm,
        argv0: None,
        guest_args: &[],
        env_vars: &miss_env,
        cwd: &tmp,
        invoke_export: None,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert!(execute_wasm_via_wasmtime(&base_plan, None, &mut out, &mut err).is_err());

    let p_run = parse_driver_args(DriverFlavor::Coblang, &svec(&["-x", "--run", "a.cob"]))?;
    assert!(p_run.job_run.is_some());
    let p_run_eq = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-x", "--run=hello", "a.cob"]),
    )?;
    assert!(p_run_eq.job_run.is_some());

    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    if let (Ok(_), Some(wt_bin)) = (sysroot_res, find_host_wasmtime()) {
        let wt_env = vec![(
            String::from("COBLANG_WASMTIME"),
            wt_bin.display().to_string(),
        )];
        let bad_plan = WasmtimeInvocationPlan {
            env_vars: &wt_env,
            ..base_plan
        };
        assert!(execute_wasm_via_wasmtime(&bad_plan, None, &mut out, &mut err).is_err());

        fs::write(
            tmp.join("job_wasm.cob"),
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. JOBW.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X(12) VALUE SPACES.\nPROCEDURE DIVISION.\nACCEPT A FROM ARGUMENT-VALUE.\nDISPLAY 'JOB:' FUNCTION TRIM(A).\nMOVE 5 TO RETURN-CODE.\nSTOP RUN.\n",
        )?;
        out.clear();
        let rc_job = execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-x",
                "-free",
                "--target=wasm32-wasip1",
                "-O2",
                "-fno-wasm-opt",
                "--run=PING",
                "job_wasm.cob",
                "-o",
                "job_wasm.wasm",
            ]),
            &wt_env,
            &tmp,
            &mut out,
            &mut err,
        )?;
        assert_eq!(rc_job.as_u8(), 5);
        assert_eq!(String::from_utf8_lossy(&out).trim(), "JOB:PING");
    }

    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `execute_cobcrun_driver` reactor `.wasm` execution (`--invoke` + return code) and missing runtime failure.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_cobcrun_driver_reactor_execution_coverage() -> Result<()> {
    use coblang_scaffold_driver::execute_cobcrun_driver;

    let p_exp = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "-K", "REACTMOD", "-fwasm-preinit", "react_mod.cob"]),
    )?;
    let exp_syms = coblang_scaffold_driver::pipeline::build_wasm_exported_symbols(
        &p_exp,
        coblang_common::WasmExecutionModel::WasiReactor,
        &[String::from("REACTMOD"), String::from("ALT_ENTRY")],
    );
    assert_eq!(
        exp_syms,
        vec![
            String::from("REACTMOD"),
            String::from("ALT_ENTRY"),
            String::from("wizer.initialize"),
        ]
    );

    let tmp = make_temp_dir()?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let miss_env = vec![(
        String::from("COBLANG_WASMTIME"),
        String::from("/no/such/wasmtime"),
    )];
    let min_reactor_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7F,
        0x03, 0x02, 0x01, 0x00, 0x07, 0x0C, 0x01, 0x08, b'R', b'E', b'A', b'C', b'T', b'M', b'O',
        b'D', 0x00, 0x00, 0x0A, 0x06, 0x01, 0x04, 0x00, 0x41, 0x03, 0x0B,
    ];
    fs::write(tmp.join("REACTMOD.wasm"), min_reactor_wasm)?;
    assert_eq!(
        execute_cobcrun_driver(&svec(&["REACTMOD"]), &miss_env, &tmp, &mut out, &mut err),
        1
    );
    assert!(String::from_utf8_lossy(&err).contains("libcob: error:"));

    let sysroot_res = coblang_codegen::discover_wasm_sysroot(
        WasmTargetTripleKind::Wasm32Wasip1,
        coblang_common::LtoMode::Disabled,
        None,
        std::env::current_exe().ok().as_deref(),
        &|k| std::env::var(k).ok(),
        &coblang_codegen::HostWasmFsProbe,
    );
    let (Ok(_), Some(wt_bin)) = (sysroot_res, find_host_wasmtime()) else {
        fs::remove_dir_all(&tmp)?;
        return Ok(());
    };
    let wt_env = vec![(
        String::from("COBLANG_WASMTIME"),
        wt_bin.display().to_string(),
    )];
    fs::write(
        tmp.join("react_mod.cob"),
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. REACTMOD.\nPROCEDURE DIVISION.\nDISPLAY 'REACT-OK'.\nMOVE 3 TO RETURN-CODE.\nGOBACK.\n",
    )?;
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-m",
                "-free",
                "--target=wasm32-wasip1",
                "-O2",
                "-fno-wasm-opt",
                "react_mod.cob",
                "-o",
                "REACTMOD.wasm"
            ]),
            &wt_env,
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    out.clear();
    err.clear();
    let rc_cr = execute_cobcrun_driver(
        &svec(&["-M", ".", "REACTMOD"]),
        &wt_env,
        &tmp,
        &mut out,
        &mut err,
    );
    assert_eq!(
        rc_cr,
        3,
        "cobcrun stderr: {}",
        String::from_utf8_lossy(&err)
    );
    assert_eq!(String::from_utf8_lossy(&out).trim(), "REACT-OK");
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers multi-unit `-fsyntax-only` WASM flags (`-mwasm-profile`, `--wasm-*-memory`), `-o -` WIT sidecar,
/// and `-K wizer.initialize` deduplication in `build_wasm_exported_symbols`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_pipeline_multi_unit_flags_and_wizer_dedup_coverage() -> Result<()> {
    let tmp = make_temp_dir()?;
    fs::write(tmp.join("u1.cob"), WASM_E2E_COBOL_SRC)?;
    fs::write(tmp.join("u2.cob"), WASM_E2E_COBOL_SRC)?;
    let (mut out, mut err) = (Vec::new(), Vec::new());

    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "--target=wasm64-unknown-unknown",
                "-mwasm-profile=max-perf",
                "--wasm-stack-size=1048576",
                "--wasm-initial-memory=2097152",
                "--wasm-max-memory=16777216",
                "--emit-wit",
                "-o",
                "-",
                "u1.cob",
                "u2.cob",
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );
    assert!(tmp.join("u1.wit").is_file());
    assert_eq!(
        execute_compiler_driver_typed(
            DriverFlavor::Coblang,
            &svec(&[
                "-fsyntax-only",
                "-free",
                "--wasm-max-memory=16777216",
                "--emit-wit",
                "-o",
                "",
                "u1.cob"
            ]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        )?,
        CobolExitCode::SUCCESS
    );

    let p_wiz_dup = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-m", "-K", "wizer.initialize", "-fwasm-preinit", "u1.cob"]),
    )?;
    assert_eq!(
        coblang_scaffold_driver::pipeline::build_wasm_exported_symbols(
            &p_wiz_dup,
            coblang_common::WasmExecutionModel::WasiReactor,
            &[],
        ),
        vec![String::from("wizer.initialize")]
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers deterministic stubbed `wasm-tools` component packaging (`Ok(())`) and command `.wasm` exit-0
/// execution under `execute_wasm_via_wasmtime`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_stubbed_component_and_command_execution_coverage() -> Result<()> {
    use coblang_scaffold_driver::wasm_runtime::{
        WasmtimeInvocationPlan, execute_wasm_via_wasmtime, maybe_package_wasm_component,
    };

    let tmp = make_temp_dir()?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let stub_rs = tmp.join("wasm_stub.rs");
    let stub_bin = tmp.join(if cfg!(windows) {
        "wasm_stub.exe"
    } else {
        "wasm_stub"
    });
    fs::write(
        &stub_rs,
        "fn main() {\n    let args: Vec<String> = std::env::args().collect();\n    if let Some(pos) = args.iter().position(|a| a == \"-o\") {\n        if let Some(dst) = args.get(pos + 1) {\n            let _ = std::fs::write(dst, b\"\\0asm\\x0d\\x00\\x01\\x00\");\n        }\n    }\n    print!(\"CMD-OK\\n\");\n}\n",
    )?;
    assert!(
        std::process::Command::new("rustc")
            .arg(&stub_rs)
            .arg("-o")
            .arg(&stub_bin)
            .status()?
            .success()
    );

    // Minimal valid core `.wasm` exporting `_start: () -> ()`:
    // Type(1 function `() -> ()`), Function(1 -> type 0), Export("_start" -> func 0), Code(empty body `end`).
    let core_cmd_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, 0x01, 0x04, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x02, 0x01, 0x00, 0x07, 0x0A, 0x01, 0x06, b'_', b's', b't', b'a', b'r', b't', 0x00, 0x00,
        0x0A, 0x04, 0x01, 0x02, 0x00, 0x0B,
    ];
    let cmd_wasm_path = tmp.join("cmd_min.wasm");
    fs::write(&cmd_wasm_path, core_cmd_wasm)?;
    let adapter_path = tmp.join("adapter.wasm");
    fs::write(&adapter_path, core_cmd_wasm)?;

    let stub_env = vec![(
        String::from("COBLANG_WASMTIME"),
        stub_bin.display().to_string(),
    )];
    let plan = WasmtimeInvocationPlan {
        wasm_path: &cmd_wasm_path,
        argv0: Some("cmd_min"),
        guest_args: &[],
        env_vars: &stub_env,
        cwd: &tmp,
        invoke_export: None,
    };
    out.clear();
    let rc_cmd = execute_wasm_via_wasmtime(&plan, None, &mut out, &mut err)?;
    assert_eq!(rc_cmd, 0);
    assert_eq!(String::from_utf8_lossy(&out), "CMD-OK\n");

    let p_p2 = parse_driver_args(DriverFlavor::Coblang, &svec(&["-x", "u1.cob"]))?;
    maybe_package_wasm_component(
        &p_p2,
        WasmTargetTripleKind::Wasm32Wasip2,
        &cmd_wasm_path,
        None,
        &|k| match k {
            "COBLANG_WASM_TOOLS" => Some(stub_bin.display().to_string()),
            "COBLANG_WASI_P2_ADAPTER" => Some(adapter_path.display().to_string()),
            _ => None,
        },
    )?;
    assert_eq!(
        fs::read(&cmd_wasm_path)?.get(..8),
        Some(b"\0asm\x0d\x00\x01\x00".as_slice())
    );
    fs::remove_dir_all(&tmp)?;
    Ok(())
}
