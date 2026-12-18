//! End-to-end matrix verification for `09A` Section 3: all 17 `Dialect` profiles (including all
//! 10 CODASYL/ANSI/ISO standards `COBOL-60` through `COBOL-2023`), all 7 `CompilationMode`s,
//! and all 5 `OptimizationLevel`s.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{DriverFlavor, Result};
use coblang_rt as _;
use coblang_scaffold_driver::execute_compiler_driver;

/// Monotonic scratch directory counter.
static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

/// Creates an isolated scratch directory under `std::env::temp_dir()`.
///
/// # Arguments
///
/// * `tag` - Disambiguating label for the temporary directory name.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_tmp_dir(tag: &str) -> Result<PathBuf> {
    let n = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("coblang_m09a_s3_{tag}_{}_{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Resolves the directory containing `libcoblang_rt` for native linking and dynamic execution.
fn find_rt_lib_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| coblang_codegen::locate_runtime_lib_dir(None, Some(&exe), &[]).ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Invokes `execute_compiler_driver` with `flavor` and `raw_args` inside `cwd`.
///
/// # Arguments
///
/// * `flavor` - Driver personality (`coblang`, `cobc`, or `gcobol`).
/// * `raw_args` - Command-line flags and input paths.
/// * `cwd` - Working directory for compilation.
fn invoke_driver(flavor: DriverFlavor, raw_args: &[&str], cwd: &Path) -> (u8, String, String) {
    let rt_dir = find_rt_lib_dir();
    let mut args: Vec<String> = raw_args.iter().map(|s| String::from(*s)).collect();
    if matches!(raw_args.first().copied(), Some("-x" | "-m" | "-shared"))
        || (flavor == DriverFlavor::Gcobol
            && !raw_args.iter().any(|f| {
                matches!(
                    *f,
                    "-E" | "-fsyntax-only" | "-S" | "-c" | "-emit-llvm" | "--emit-mlir"
                )
            }))
    {
        args.push(format!("-L{}", rt_dir.display()));
    }
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let rc = execute_compiler_driver(flavor, &args, &[], cwd, &mut out_buf, &mut err_buf);
    (
        rc,
        String::from_utf8_lossy(&out_buf).into_owned(),
        String::from_utf8_lossy(&err_buf).into_owned(),
    )
}

/// Runs a compiled native executable and returns its captured stdout.
///
/// # Arguments
///
/// * `bin_path` - Path to the compiled native binary.
///
/// # Errors
///
/// Returns `CoblangError` if `output` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_native_bin(bin_path: &Path) -> Result<String> {
    let rt_dir = find_rt_lib_dir();
    let mut cmd = Command::new(bin_path);
    cmd.env("DYLD_LIBRARY_PATH", &rt_dir)
        .env("LD_LIBRARY_PATH", &rt_dir);
    #[cfg(windows)]
    {
        let path_val = match std::env::var("PATH") {
            Ok(p) => format!("{};{p}", rt_dir.display()),
            Err(_) => rt_dir.display().to_string(),
        };
        cmd.env("PATH", path_val);
    }
    let run = cmd.output()?;
    assert!(
        run.status.success(),
        "binary `{}` failed ({:?}): {}",
        bin_path.display(),
        run.status.code(),
        String::from_utf8_lossy(&run.stderr)
    );
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// Verifies all 17 `Dialect` profiles (including all 10 COBOL standards) and CLI flag aliases compile and execute end-to-end.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section3_all_11_dialects_compile_and_execute_e2e() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. DIALECTT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9(4) VALUE 1200.
01 WS-B PIC 9(4) VALUE 34.
01 WS-C PIC 9(4) VALUE 0.
PROCEDURE DIVISION.
    ADD WS-A WS-B GIVING WS-C.
    DISPLAY WS-C.
    STOP RUN.
";
    let src_60 = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. DIALTEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A SIZE IS 4 DIGITS CLASS IS NUMERIC VALUE 1200.
01 WS-B SIZE IS 4 DIGITS CLASS IS NUMERIC VALUE 34.
01 WS-C SIZE IS 4 DIGITS CLASS IS NUMERIC VALUE 0.
PROCEDURE DIVISION.
    ADD WS-A WS-B GIVING WS-C.
    DISPLAY WS-C.
    STOP RUN.
";
    let dialect_cases: &[(&str, &[&str])] = &[
        ("default", &["-std=default"]),
        ("cobol60", &["-std=cobol60"]),
        ("cobol_60", &["-std=cobol-60"]),
        ("cobol61", &["-std=cobol61"]),
        ("cobol_61", &["-std=cobol-61"]),
        ("cobol61ext", &["-std=cobol61ext"]),
        ("cobol_61_extended", &["-std=cobol-61-extended"]),
        ("cobol65", &["-std=cobol65"]),
        ("cobol_65", &["-std=cobol-65"]),
        ("cobol68", &["-std=cobol68"]),
        ("cobol_68", &["-std=cobol-68"]),
        ("cobol74", &["-std=cobol74"]),
        ("cobol_74", &["-std=cobol-74"]),
        ("cobol85", &["-std=cobol85"]),
        ("cobol_85", &["-std=cobol-85"]),
        ("cobol2002", &["-std=cobol2002"]),
        ("cobol_2002", &["-std=cobol-2002"]),
        ("cobol2014", &["-std=cobol2014"]),
        ("cobol_2014", &["-std=cobol-2014"]),
        ("cobol2023", &["-std=cobol2023"]),
        ("cobol_2023", &["-std=cobol-2023"]),
        ("iso_alias", &["-dialect", "iso"]),
        ("gnu_std", &["-std=gnu"]),
        ("gnu_dialect", &["-dialect", "gnu"]),
        ("ibm_std", &["-std=ibm"]),
        ("mvs_std", &["-std=mvs"]),
        ("ibm_dialect", &["-dialect", "ibm"]),
        ("mf_std", &["-std=mf"]),
        ("mf_dialect", &["-dialect", "mf"]),
        ("bs2000", &["-std=bs2000"]),
        ("acu", &["-std=acu"]),
        ("xopen", &["-std=xopen"]),
    ];

    let dir = make_tmp_dir("dialects")?;
    fs::write(dir.join("prog.cob"), src)?;
    fs::write(dir.join("prog60.cob"), src_60)?;

    for (tag, flags) in dialect_cases {
        let bin_name = format!("prog_{tag}.bin");
        let src_file = if matches!(*tag, "cobol60" | "cobol_60") {
            "prog60.cob"
        } else {
            "prog.cob"
        };
        let mut args = vec!["-x", "-free"];
        args.extend_from_slice(flags);
        args.extend_from_slice(&[src_file, "-o", &bin_name]);
        let (rc, _out, err) = invoke_driver(DriverFlavor::Coblang, &args, &dir);
        assert_eq!(rc, 0, "dialect `{tag}` failed: {err}");
        let stdout = run_native_bin(&dir.join(&bin_name))?;
        assert_eq!(stdout.trim(), "1234", "unexpected output for `{tag}`");
    }

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `PreprocessOnly` (`-E`), `SyntaxOnly` (`-fsyntax-only`), `EmitLlvmIr` (`-emit-llvm` & `--emit-mlir`),
/// `EmitAssembly` (`-S`), and `CompileObject` (`-c` + object linking).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section3_preprocess_syntax_ir_asm_and_object_modes_e2e() -> Result<()> {
    let dir = make_tmp_dir("modes_front")?;
    fs::write(
        dir.join("inc.cpy"),
        r#"01 WS-MSG PIC X(9) VALUE "MODE-PASS".
"#,
    )?;
    let src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. MODETEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
COPY inc.
PROCEDURE DIVISION.
    DISPLAY WS-MSG.
    STOP RUN.
";
    fs::write(dir.join("MODETEST.cob"), src)?;

    let (rc_e, out_e, err_e) = invoke_driver(
        DriverFlavor::Coblang,
        &["-E", "-free", "-I", ".", "MODETEST.cob"],
        &dir,
    );
    assert_eq!(rc_e, 0, "-E failed: {err_e}");
    assert!(out_e.contains("MODE-PASS"));

    let (rc_syn, _, err_syn) = invoke_driver(
        DriverFlavor::Coblang,
        &["-fsyntax-only", "-free", "-I", ".", "MODETEST.cob"],
        &dir,
    );
    assert_eq!(rc_syn, 0, "-fsyntax-only failed: {err_syn}");

    let (rc_mlir, out_mlir, err_mlir) = invoke_driver(
        DriverFlavor::Coblang,
        &["--emit-mlir", "-free", "-I", ".", "MODETEST.cob"],
        &dir,
    );
    assert_eq!(rc_mlir, 0, "--emit-mlir failed: {err_mlir}");
    assert!(out_mlir.contains("cobol."));

    let (rc_ll, _, err_ll) = invoke_driver(
        DriverFlavor::Coblang,
        &[
            "-emit-llvm",
            "-free",
            "-I",
            ".",
            "MODETEST.cob",
            "-o",
            "MODETEST.ll",
        ],
        &dir,
    );
    assert_eq!(rc_ll, 0, "-emit-llvm failed: {err_ll}");
    let ll_text = fs::read_to_string(dir.join("MODETEST.ll"))?;
    assert!(ll_text.contains("define "));

    let (rc_s, _, err_s) = invoke_driver(
        DriverFlavor::Coblang,
        &["-S", "-free", "-I", ".", "MODETEST.cob", "-o", "MODETEST.s"],
        &dir,
    );
    assert_eq!(rc_s, 0, "-S failed: {err_s}");
    assert!(fs::metadata(dir.join("MODETEST.s"))?.len() > 0);

    let (rc_c, _, err_c) = invoke_driver(
        DriverFlavor::Coblang,
        &[
            "-c",
            "-free",
            "-I",
            ".",
            "-main",
            "MODETEST.cob",
            "-o",
            "MODETEST.o",
        ],
        &dir,
    );
    assert_eq!(rc_c, 0, "-c failed: {err_c}");
    assert!(dir.join("MODETEST.o").is_file());
    let (rc_link_o, _, err_link_o) = invoke_driver(
        DriverFlavor::Coblang,
        &["-x", "MODETEST.o", "-o", "from_obj.bin"],
        &dir,
    );
    assert_eq!(rc_link_o, 0, "linking .o failed: {err_link_o}");
    assert_eq!(
        run_native_bin(&dir.join("from_obj.bin"))?.trim(),
        "MODE-PASS"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `CompileModule` (`-m` and `-shared` via `cobcrun`) and `BuildExecutable` (`-x` and `gcobol` default).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section3_module_and_executable_modes_e2e() -> Result<()> {
    let dir = make_tmp_dir("modes_back")?;
    fs::write(
        dir.join("inc.cpy"),
        r#"01 WS-MSG PIC X(9) VALUE "MODE-PASS".
"#,
    )?;
    let src = r"IDENTIFICATION DIVISION.
PROGRAM-ID. MODETEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
COPY inc.
PROCEDURE DIVISION.
    DISPLAY WS-MSG.
    STOP RUN.
";
    fs::write(dir.join("MODETEST.cob"), src)?;

    for (flag, sub_dir_name) in [("-m", "mod_m"), ("-shared", "mod_sh")] {
        let mod_dir = dir.join(sub_dir_name);
        fs::create_dir_all(&mod_dir)?;
        fs::write(
            mod_dir.join("inc.cpy"),
            r#"01 WS-MSG PIC X(9) VALUE "MODE-PASS".
"#,
        )?;
        fs::write(mod_dir.join("MODETEST.cob"), src)?;
        let (rc_m, _, err_m) = invoke_driver(
            DriverFlavor::Cobc,
            &[flag, "-free", "-I", ".", "MODETEST.cob"],
            &mod_dir,
        );
        assert_eq!(rc_m, 0, "{flag} failed: {err_m}");
        let rt_dir = find_rt_lib_dir();
        let mut cr_cmd = Command::new(env!("CARGO_BIN_EXE_cobcrun-shim"));
        cr_cmd
            .args(["-M", ".", "MODETEST"])
            .current_dir(&mod_dir)
            .env("COBLANG_RT_LIB_DIR", &rt_dir)
            .env("DYLD_LIBRARY_PATH", &rt_dir)
            .env("LD_LIBRARY_PATH", &rt_dir);
        #[cfg(windows)]
        {
            let path_val = match std::env::var("PATH") {
                Ok(p) => format!("{};{p}", rt_dir.display()),
                Err(_) => rt_dir.display().to_string(),
            };
            cr_cmd.env("PATH", path_val);
        }
        let cr_run = cr_cmd.output()?;
        assert!(
            cr_run.status.success(),
            "cobcrun failed: {}",
            String::from_utf8_lossy(&cr_run.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&cr_run.stdout).trim(), "MODE-PASS");
    }

    let (rc_x, _, err_x) = invoke_driver(
        DriverFlavor::Coblang,
        &["-x", "-free", "-I", ".", "MODETEST.cob", "-o", "mode_x.bin"],
        &dir,
    );
    assert_eq!(rc_x, 0, "-x failed: {err_x}");
    assert_eq!(run_native_bin(&dir.join("mode_x.bin"))?.trim(), "MODE-PASS");

    let (rc_gcob, _, err_gcob) = invoke_driver(
        DriverFlavor::Gcobol,
        &["-free", "-I", ".", "MODETEST.cob", "-o", "mode_gcob.bin"],
        &dir,
    );
    assert_eq!(rc_gcob, 0, "gcobol default failed: {err_gcob}");
    assert_eq!(
        run_native_bin(&dir.join("mode_gcob.bin"))?.trim(),
        "MODE-PASS"
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies all 5 `OptimizationLevel`s (`-O0`, `-O1`/`-O`, `-O2`, `-O3`/`-Ofast`, `-Os`/`-Oz`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section3_all_5_optimization_levels_e2e() -> Result<()> {
    let src = r#"IDENTIFICATION DIVISION.
PROGRAM-ID. OPTTEST.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I   PIC 9(4) COMP-5 VALUE 0.
01 WS-ACC PIC S9(7)V99 COMP-3 VALUE 0.
01 WS-TAG PIC X(4) VALUE SPACES.
PROCEDURE DIVISION.
    MOVE "OPT=" TO WS-TAG.
    PERFORM 10 TIMES
        ADD 1 TO WS-I
        COMPUTE WS-ACC = WS-ACC + (WS-I * 1.25)
    END-PERFORM.
    DISPLAY WS-TAG WS-ACC.
    STOP RUN.
"#;
    let dir = make_tmp_dir("opt")?;
    fs::write(dir.join("opt.cob"), src)?;

    let mut baseline_out: Option<String> = None;
    for (tag, flag) in [
        ("o0", "-O0"),
        ("o1", "-O1"),
        ("o_short", "-O"),
        ("o2", "-O2"),
        ("o3", "-O3"),
        ("ofast", "-Ofast"),
        ("os", "-Os"),
        ("oz", "-Oz"),
    ] {
        let bin_name = format!("opt_{tag}.bin");
        let (rc, _, err) = invoke_driver(
            DriverFlavor::Coblang,
            &["-x", "-free", flag, "opt.cob", "-o", &bin_name],
            &dir,
        );
        assert_eq!(rc, 0, "opt flag `{flag}` failed: {err}");
        let out = run_native_bin(&dir.join(&bin_name))?;
        assert_eq!(out.trim(), "OPT=+0000068.75", "mismatch under `{flag}`");
        if let Some(prev) = &baseline_out {
            assert_eq!(&out, prev);
        } else {
            baseline_out = Some(out);
        }
    }

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies era-authentic fixed-format programs compile and execute natively across historical standards
///
/// (`COBOL-60`, `COBOL-61`, `COBOL-61 Extended`, `COBOL-65`, `COBOL-68`, `COBOL-74`, `COBOL-85`, `COBOL-2002`, `COBOL-2014`, `COBOL-2023`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn section3_all_10_cobol_standards_historical_features_e2e() -> Result<()> {
    let dir = make_tmp_dir("era10")?;

    let cob60_src = "\
000100 IDENTIFICATION DIVISION.
000200 PROGRAM-ID. C60DEMO.
000300 AUTHOR. CODASYL-1960.
000400 DATA DIVISION.
000500 WORKING-STORAGE SECTION.
000600 01 WS-A SIZE IS 2 DIGITS CLASS IS NUMERIC VALUE 25.
000700 01 WS-B SIZE IS 2 DIGITS CLASS IS NUMERIC VALUE 10.
000800 01 WS-TXT SIZE IS 4 CHARACTERS CLASS IS ALPHANUMERIC VALUE 'A1A2'.
000900 CONSTANT SECTION.
001000 01 K-TAG SIZE IS 3 CHARACTERS CLASS IS ALPHANUMERIC VALUE 'C60'.
001100 PROCEDURE DIVISION.
001200 P-COMMENT.
001300     NOTE THIS WHOLE PARAGRAPH IS IGNORED BY COBOL-60.
001400 P-RUN.
001500     EXAMINE WS-TXT REPLACING ALL 'A' BY 'B'.
001600     IF WS-A EXCEEDS WS-B AND WS-A UNEQUAL TO 0
001700         DISPLAY K-TAG ':' WS-TXT
001800     OTHERWISE
001900         DISPLAY 'BAD'.
002000     STOP RUN.
";
    fs::write(dir.join("c60.cob"), cob60_src)?;
    for (std_flag, tag) in [
        ("-std=cobol-60", "60"),
        ("-std=cobol-61", "61"),
        ("-std=cobol-61-extended", "61e"),
        ("-std=cobol-65", "65"),
    ] {
        let bin = format!("c_{tag}.bin");
        let (rc, _, err) = invoke_driver(
            DriverFlavor::Coblang,
            &["-x", std_flag, "c60.cob", "-o", &bin],
            &dir,
        );
        assert_eq!(rc, 0, "`{std_flag}` failed: {err}");
        assert_eq!(run_native_bin(&dir.join(&bin))?.trim(), "C60:B1B2");
    }

    let cob68_74_src = "\
000100 IDENTIFICATION DIVISION.
000200 PROGRAM-ID. C74DEMO.
000300 DATA DIVISION.
000400 WORKING-STORAGE SECTION.
000500 01 G-TBL.
000600    05 FILLER PIC X(2) VALUE 'K1'.
000700    05 FILLER PIC X(2) VALUE 'K2'.
000800 01 TBL REDEFINES G-TBL.
000900    05 ITEM OCCURS 2 INDEXED BY IDX PIC X(2).
001000 PROCEDURE DIVISION.
001100 P-MAIN.
001200     SET IDX TO 1.
001300     SEARCH ITEM
001400         WHEN ITEM(IDX) = 'K2' DISPLAY 'FOUND:' ITEM(IDX).
001500     STOP RUN.
";
    fs::write(dir.join("c74.cob"), cob68_74_src)?;
    for (std_flag, tag) in [
        ("-std=cobol-68", "68"),
        ("-std=cobol-74", "74"),
        ("-std=cobol-85", "85"),
        ("-std=cobol-2002", "02"),
        ("-std=cobol-2014", "14"),
        ("-std=cobol-2023", "23"),
    ] {
        let bin = format!("s_{tag}.bin");
        let (rc, _, err) = invoke_driver(
            DriverFlavor::Coblang,
            &["-x", "-fixed", std_flag, "c74.cob", "-o", &bin],
            &dir,
        );
        assert_eq!(rc, 0, "`{std_flag}` failed: {err}");
        assert_eq!(run_native_bin(&dir.join(&bin))?.trim(), "FOUND:K2");
    }

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
