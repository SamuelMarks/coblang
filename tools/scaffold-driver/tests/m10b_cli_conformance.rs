//! Exhaustive CLI conformance and branch coverage tests for Track `10B` (`cobc`, `cobcrun`,
//! Makefile dependencies, C header checking, caret/absolute-path diagnostics, and `.cfg` files).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::{Path, PathBuf};

use coblang_common::{DriverFlavor, Result};
use coblang_rt as _;
use coblang_scaffold_driver::{
    execute_cobcrun_driver, execute_compiler_driver, execute_compiler_driver_with_stdin,
    parse_driver_args,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Horizontal tab character (`0x09`).
const TAB: char = '\u{0009}';
/// Double-quote character (`0x22`).
const DQ: char = '\u{0022}';
/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';

/// Converts a slice of `&str` into `Vec<String>`.
///
/// # Arguments
///
/// * `items` - String slices to clone.
fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| String::from(*s)).collect()
}

/// Locates `libcoblang_rt.{dylib,so}` across Cargo `target` / `llvm-cov-target` build directories.
fn find_rt_lib_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    for anc in exe.ancestors().skip(1).take(8) {
        let mut cands = vec![
            anc.to_path_buf(),
            anc.join("deps"),
            anc.join("debug"),
            anc.join("debug/deps"),
        ];
        if let Ok(entries) = std::fs::read_dir(anc.join("build").join("coblang-rt-abi")) {
            for entry in entries.flatten() {
                cands.push(entry.path().join("out"));
            }
        }
        for cand in cands {
            if coblang_codegen::has_runtime_lib(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

/// Runs `cobc` in-process and returns `(exit_code, stdout, stderr)`.
///
/// # Arguments
///
/// * `args` - CLI arguments excluding `argv[0]`.
/// * `env_vars` - Ambient `(KEY, VALUE)` overrides.
/// * `cwd` - Working directory.
fn run_cobc(args: &[&str], env_vars: &[(String, String)], cwd: &Path) -> (u8, String, String) {
    let mut full_env = env_vars.to_vec();
    if !full_env.iter().any(|(k, _)| k == "COBLANG_RT_LIB_DIR")
        && let Some(rt) = find_rt_lib_dir()
    {
        full_env.push((
            String::from("COBLANG_RT_LIB_DIR"),
            rt.to_string_lossy().into_owned(),
        ));
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_compiler_driver(
        DriverFlavor::Cobc,
        &svec(args),
        &full_env,
        cwd,
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// Runs `cobcrun` in-process and returns `(exit_code, stdout, stderr)`.
///
/// # Arguments
///
/// * `args` - CLI arguments excluding `argv[0]`.
/// * `env_vars` - Ambient `(KEY, VALUE)` overrides.
/// * `cwd` - Working directory.
fn run_crun(args: &[&str], env_vars: &[(String, String)], cwd: &Path) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_cobcrun_driver(&svec(args), env_vars, cwd, &mut out, &mut err);
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// Exercises all `cobc` informational queries (`--version`, `--dumpversion`, `--help`, `--info`,
/// `--list-*`, `--gentable=*`) and CLI option validation error paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_informational_queries_and_cli_validation_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-queries-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    for query_flag in [
        "--version",
        "-V",
        "-dumpversion",
        "--dumpversion",
        "--help",
        "-h",
        "--info",
        "-i",
        "--list-reserved",
        "--list-intrinsics",
        "--list-mnemonics",
        "--list-system",
        "--list-exceptions",
        "--list-registers",
        "--gentable=IBM500,ASCII",
        "--gentable=IBM500,ASCII+",
        "--generate-ebcdic-table=IBM037,ISO8859-1",
    ] {
        let (rc, out, _) = run_cobc(&[query_flag], &[], &tmp);
        assert_eq!(rc, 0, "query {query_flag} failed");
        assert!(!out.is_empty(), "query {query_flag} produced empty stdout");
    }

    assert_eq!(run_cobc(&["--gentable", "IBM500,ASCII"], &[], &tmp).0, 0);
    assert_eq!(
        run_cobc(&["--generate-ebcdic-table", "IBM500,ASCII"], &[], &tmp).0,
        0
    );
    assert_eq!(run_cobc(&["--gentable=BAD,SPEC"], &[], &tmp).0, 1);

    for bad_cli in [
        &["--gentable"][..],
        &["-K"][..],
        &["-A"][..],
        &["-Q"][..],
        &["--include"][..],
        &["--copy"][..],
        &["-MF"][..],
        &["-MT"][..],
        &["-MQ"][..],
        &["--bogus-unknown-flag"][..],
        &["-Wbogus-warn", "missing.cob"][..],
    ] {
        assert_ne!(run_cobc(bad_cli, &[], &tmp).0, 0);
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises invalid filenames, missing files, duplicate `-` stdin, `TMPDIR`/`TMP`/`TEMP` warnings,
/// and stdin (`-`) compilation into `a.out`, `a.so`, `a.o`, and `<stdin>` `-E`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_stdin_invalid_filenames_and_temp_env_warnings() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-stdin-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. STDINPROG.{LF}       PROCEDURE DIVISION.{LF}           DISPLAY {DQ}HI{DQ} NO ADVANCING.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("ok.cob"), &src)?;

    for bad_input in ["missing.cob", "wild*.cob", "quest?.cob"] {
        assert_eq!(run_cobc(&["-fsyntax-only", bad_input], &[], &tmp).0, 1);
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(&["-fsyntax-only", "-", "-"]),
            &[],
            &tmp,
            &mut src.as_bytes(),
            &mut out,
            &mut err,
        ),
        1
    );

    let bad_tmp_env = vec![
        (String::from("TMPDIR"), String::from("/no_such_coblang_tmp")),
        (String::from("TMP"), String::from("/also_missing")),
    ];
    let (rc_tmp, _, err_tmp) = run_cobc(&["-fsyntax-only", "ok.cob"], &bad_tmp_env, &tmp);
    assert_eq!(rc_tmp, 0);
    assert!(err_tmp.contains("Temporary directory TMPDIR is invalid"));

    for stdin_args in [
        &["-E", "-"][..],
        &["-c", "-"][..],
        &["-m", "-"][..],
        &["-x", "-"][..],
    ] {
        out.clear();
        err.clear();
        let rc = execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(stdin_args),
            &[],
            &tmp,
            &mut src.as_bytes(),
            &mut out,
            &mut err,
        );
        assert_eq!(
            rc,
            0,
            "stdin {stdin_args:?}: {}",
            String::from_utf8_lossy(&err)
        );
    }
    assert!(
        tmp.join(if cfg!(windows) { "a.obj" } else { "a.o" })
            .is_file()
    );
    assert!(
        tmp.join(if cfg!(windows) { "a.dll" } else { "a.so" })
            .is_file()
    );
    assert!(
        tmp.join(if cfg!(windows) { "a.exe" } else { "a.out" })
            .is_file()
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `-M`, `-MM`, `-MD`, `-MF`, `-MT`, `-MQ`, `-MP`, `-MG` Makefile dependency rules,
/// `-o` extension stage inference (`.i`, `.c`, `.s`, `.o`), `-save-temps`, and `-j` job execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_dependencies_output_routing_save_temps_and_job_run() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-deps-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("inc"))?;

    std::fs::write(
        tmp.join("inc/CP1.CPY"),
        format!("       01 WS-A PIC X(2) VALUE {DQ}OK{DQ}.{LF}"),
    )?;
    let main_cob = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. PROG.{LF}       DATA DIVISION.{LF}       WORKING-STORAGE SECTION.{LF}       COPY CP1.{LF}       PROCEDURE DIVISION.{LF}           DISPLAY WS-A NO ADVANCING.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("prog.cob"), &main_cob)?;

    let (rc_m, out_m, _) = run_cobc(
        &[
            "-M",
            "-MP",
            "-MT",
            "custom.o",
            "-MQ",
            "$q target",
            "-I",
            "inc/",
            "prog.cob",
        ],
        &[],
        &tmp,
    );
    assert_eq!(rc_m, 0);
    assert!(out_m.contains(&format!("custom.o $$q{BS} target:")));
    assert!(out_m.contains("CP1.CPY:"));

    assert_eq!(
        run_cobc(
            &[
                "-x",
                "-MD",
                "-MF",
                "deps/out.d",
                "-Iinc/",
                "-o",
                "sub/prog",
                "prog.cob"
            ],
            &[],
            &tmp,
        )
        .0,
        0
    );
    assert!(tmp.join("deps/out.d").is_file());
    let sub_exe = if cfg!(windows) {
        "sub/prog.exe"
    } else {
        "sub/prog"
    };
    assert!(tmp.join(sub_exe).is_file());

    std::fs::write(
        tmp.join("mg.cob"),
        format!(
            "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. MGP.{LF}       PROCEDURE DIVISION.{LF}       COPY MISSINGBOOK.{LF}           STOP RUN.{LF}"
        ),
    )?;
    let (rc_mg, out_mg, _) = run_cobc(&["-MM", "-MG", "mg.cob"], &[], &tmp);
    assert_eq!(rc_mg, 0);
    assert!(out_mg.contains("MISSINGBOOK"));

    // Verify `-o` suffix inference (.i -> .c -> .o -> exe), `-save-temps=st`, and `-j` job execution.
    assert_eq!(
        run_cobc(&["-Iinc", "prog.cob", "-o", "prog.i"], &[], &tmp).0,
        0
    );
    assert_eq!(run_cobc(&["-x", "prog.i", "-o", "prog.c"], &[], &tmp).0, 0);
    assert_eq!(run_cobc(&["-x", "prog.c", "-o", "prog.o"], &[], &tmp).0, 0);
    assert_eq!(
        run_cobc(&["-Iinc", "prog.cob", "-o", "prog.s"], &[], &tmp).0,
        0
    );
    assert_eq!(
        run_cobc(
            &[
                "-x",
                "-save-temps=st",
                "-j",
                "-Iinc",
                "prog.cob",
                "-o",
                "prog_job"
            ],
            &[],
            &tmp,
        )
        .0,
        0
    );
    assert!(tmp.join("st/prog.c").is_file());
    assert!(tmp.join("st/prog.i").is_file());
    let st_obj = if cfg!(windows) {
        "st/prog.obj"
    } else {
        "st/prog.o"
    };
    assert!(tmp.join(st_obj).is_file());

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `-A` / `-Q` / `--include <hdr.h>` C prototype checking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_c_headers_prototype_validation() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-chdr-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    std::fs::write(
        tmp.join("good.h"),
        format!(
            "int ext_fn(char *a, int b);{LF}void zero_fn(void);{LF}int var_fn(const char *fmt, ...);{LF}"
        ),
    )?;
    std::fs::write(
        tmp.join("bad.h"),
        format!("this is not valid C syntax {{{LF}"),
    )?;
    std::fs::write(
        tmp.join("cprog.cob"),
        format!(
            "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. CPROG.{LF}       DATA DIVISION.{LF}       WORKING-STORAGE SECTION.{LF}       01 A PIC X(4).{LF}       PROCEDURE DIVISION.{LF}           CALL STATIC {DQ}ext_fn{DQ} USING A.{LF}           STOP RUN.{LF}"
        ),
    )?;
    assert_eq!(
        run_cobc(
            &["-fsyntax-only", "--include", "bad.h", "cprog.cob"],
            &[],
            &tmp
        )
        .0,
        1
    );
    assert_eq!(
        run_cobc(
            &["-fsyntax-only", "--include=missing.h", "cprog.cob"],
            &[],
            &tmp,
        )
        .0,
        1
    );
    let (_, _, err_arity) = run_cobc(
        &[
            "-fsyntax-only",
            "-A",
            "-O1",
            "-Q",
            "-Wl,-v",
            "-K",
            "ext_fn",
            "-static",
            "--include=good.h",
            "cprog.cob",
        ],
        &[],
        &tmp,
    );
    assert!(err_arity.contains("ext_fn"));
    assert_eq!(
        run_cobc(
            &["-fsyntax-only", "--copy=nope_book", "cprog.cob"],
            &[],
            &tmp
        )
        .0,
        1
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises caret/line-number diagnostics, `-fdiagnostics-absolute-paths`, and multi-unit duplicate `PROGRAM-ID` linking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_caret_diagnostics_and_multi_unit_dedup() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-caret-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    std::fs::write(tmp.join("empty.cob"), format!("{LF}{LF}"))?;
    let (_, _, err_eof) = run_cobc(
        &[
            "-fsyntax-only",
            "-fdiagnostics-show-caret",
            "-fdiagnostics-show-line-numbers",
            "-fdiagnostics-absolute-paths",
            "empty.cob",
        ],
        &[],
        &tmp,
    );
    assert!(err_eof.contains("empty.cob:3: error:"));

    let long_pad = "X".repeat(80);
    std::fs::write(
        tmp.join("caret.cob"),
        format!(
            "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. CARET.{LF}       PROCEDURE DIVISION.{LF}{TAB}BOGUSVERB {long_pad}.{LF}"
        ),
    )?;
    let (_, _, err_caret) = run_cobc(
        &[
            "-fsyntax-only",
            "-fdiagnostics-show-caret",
            "-fdiagnostics-show-line-numbers",
            "caret.cob",
        ],
        &[],
        &tmp,
    );
    assert!(err_caret.contains(" | "));
    assert!(err_caret.contains("..."));

    let dup = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. DUP.{LF}       PROCEDURE DIVISION.{LF}           EXIT PROGRAM.{LF}"
    );
    std::fs::write(tmp.join("u1.cob"), &dup)?;
    std::fs::write(tmp.join("u2.cob"), &dup)?;
    assert_eq!(
        run_cobc(&["-b", "-o", "dup.so", "u1.cob", "u2.cob"], &[], &tmp).0,
        0
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises `cobc` `.conf` prevalidation (`missing`, `recursive include`, incomplete dialect)
/// and `cobcrun` `--help`, `--info`, `--dumpversion`, `--runtime-conf`, and `.cfg` validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_and_cobcrun_configuration_validation_and_reports() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cfg-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    std::fs::write(
        tmp.join("p.cob"),
        format!(
            "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P.{LF}       PROCEDURE DIVISION.{LF}           STOP RUN.{LF}"
        ),
    )?;
    std::fs::write(
        tmp.join("cyc_a.conf"),
        format!("include {DQ}cyc_b.conf{DQ}{LF}"),
    )?;
    std::fs::write(
        tmp.join("cyc_b.conf"),
        format!("include {DQ}cyc_a.conf{DQ}{LF}"),
    )?;
    std::fs::write(tmp.join("incomp.conf"), format!("name: {DQ}Incomp{DQ}{LF}"))?;

    assert_eq!(
        run_cobc(&["-conf=missing.conf", "-fsyntax-only", "p.cob"], &[], &tmp).0,
        1
    );
    assert_eq!(
        run_cobc(&["-conf=cyc_a.conf", "-fsyntax-only", "p.cob"], &[], &tmp).0,
        1
    );
    let (rc_inc, _, err_inc) =
        run_cobc(&["-conf=incomp.conf", "-fsyntax-only", "p.cob"], &[], &tmp);
    assert_eq!(rc_inc, 1);
    assert!(err_inc.contains("missing definitions:"));

    // cobcrun flags, runtime config loading, recursion, tag validation, and template expansion.
    for ok_flag in [
        "--version",
        "--dumpversion",
        "--help",
        "--info",
        "--runtime-conf",
    ] {
        assert_eq!(run_crun(&["-q", "-v", ok_flag], &[], &tmp).0, 0);
    }
    for err_args in [
        &["-q"][..],
        &["-q", "-badopt"][..],
        &["-q", "-M"][..],
        &["-q", "-M", "", "p"][..],
        &["-q", "-M", "p"][..],
        &["-q", "-c"][..],
        &["-c", "missing.cfg", "--runtime-conf"][..],
    ] {
        assert_eq!(run_crun(err_args, &[], &tmp).0, 1);
    }

    std::fs::write(
        tmp.join("good.cfg"),
        format!(
            "includeif {DQ}opt_missing.cfg{DQ}{LF}physical_cancel true{LF}setenv COB_EXIT_MSG {DQ}bye ${{USER:-guest}}{DQ}{LF}alias ALIAS_A = TARGET_A{LF}"
        ),
    )?;
    let (rc_good, out_good, _) = run_crun(&["-c", "good.cfg", "--runtime-conf"], &[], &tmp);
    assert_eq!(rc_good, 0);
    assert!(out_good.contains("COB_PHYSICAL_CANCEL"));
    assert_eq!(run_crun(&["good.cfg", "--runtime-conf"], &[], &tmp).0, 0);

    std::fs::write(
        tmp.join("bad.cfg"),
        format!(
            "novar{LF}physical_cancel nope{LF}load_case bad{LF}varseq_format big{LF}sort_chunk 4K{LF}sort_memory 4G{LF}setenv onlyname{LF}sort_chunk{LF}trace_file a:b{LF}"
        ),
    )?;
    let (rc_bad, _, err_bad) = run_crun(&["-c", "bad.cfg", "--runtime-conf"], &[], &tmp);
    assert_eq!(rc_bad, 1);
    assert!(err_bad.contains("unknown configuration tag 'novar'"));

    let _ignored = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-b", "-O", "-Os", "-Iinc", "-Llib", "-lm", "-oout.so", "p.cob",
        ]),
    )?;

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
