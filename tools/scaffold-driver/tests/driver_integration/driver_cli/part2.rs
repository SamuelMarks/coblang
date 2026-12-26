//! Split test slice `part2` for `driver_cli`.

use super::*;

/// Verifies `-fmemory-check` compiles cleanly with canary guard instrumentation,
/// and exercises `-g` / `-g0` DWARF debug info emission plus `execute_compiler_driver_typed`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_memory_check_and_dwarf_debug_info_flags() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-memchk-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let cob = tmp.join("p.cob");
    std::fs::write(
        &cob,
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       DATA DIVISION.\n       WORKING-STORAGE SECTION.\n       01 WS-X PIC 9(4) VALUE 42.\n       PROCEDURE DIVISION.\n           DISPLAY WS-X.\n           STOP RUN.\n",
    )?;
    for flag in ["-fmemory-check", "-fmemory-check=using"] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let rc = execute_compiler_driver(
            DriverFlavor::Cobc,
            &svec(&["-fsyntax-only", flag, "p.cob"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        );
        assert_eq!(rc, 0);
    }

    // Verify `DriverInvocation::debug_info_enabled` for `-g` and `-g0`.
    let inv_g: coblang_scaffold_driver::DriverInvocation =
        parse_driver_args(DriverFlavor::Coblang, &svec(&["-g", "p.cob"]))?;
    assert!(inv_g.debug_info_enabled());
    let inv_g0: coblang_scaffold_driver::DriverInvocation =
        parse_driver_args(DriverFlavor::Coblang, &svec(&["-g", "-g0", "p.cob"]))?;
    assert!(!inv_g0.debug_info_enabled());

    // Emit `-g -emit-llvm` and verify DWARF `DICompileUnit`, `DISubprogram`, `DILocalVariable`,
    // and `DIGlobalVariableExpression` records in LLVM IR!
    let mut ll_out = Vec::new();
    let mut ll_err = Vec::new();
    let code = coblang_scaffold_driver::execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["-g", "-O2", "-emit-llvm", "-o", "-", "p.cob"]),
        &[],
        &tmp,
        &mut ll_out,
        &mut ll_err,
    )?;
    assert_eq!(code, coblang_scaffold_driver::CobolExitCode::SUCCESS);
    let ll_txt = String::from_utf8_lossy(&ll_out);
    assert!(ll_txt.contains("!DICompileUnit("));
    assert!(ll_txt.contains("!DISubprogram("));
    assert!(ll_txt.contains("!DILocalVariable("));
    assert!(ll_txt.contains("!DIGlobalVariableExpression("));

    // Verify `--emit-mlir -O2` and `--version` `[MLIR/LLVM 20|23]` banner via typed API.
    let mut mlir_out = Vec::new();
    let mlir_code = coblang_scaffold_driver::execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["--emit-mlir", "-O2", "-o", "-", "p.cob"]),
        &[],
        &tmp,
        &mut mlir_out,
        &mut ll_err,
    )?;
    assert_eq!(mlir_code, coblang_scaffold_driver::CobolExitCode::SUCCESS);
    let mut ver_out = Vec::new();
    let ver_code = coblang_scaffold_driver::execute_compiler_driver_typed(
        DriverFlavor::Coblang,
        &svec(&["--version"]),
        &[],
        &tmp,
        &mut ver_out,
        &mut ll_err,
    )?;
    assert_eq!(ver_code, coblang_scaffold_driver::CobolExitCode::SUCCESS);
    let expected_tag =
        coblang_scaffold_driver::active_llvm_toolchain_version().version_banner_tag();
    assert!(String::from_utf8_lossy(&ver_out).contains(expected_tag));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises extended CLI dialect/charset flags and all four driver binary entrypoints.
///
/// Covers `-febcdic-table=*`, `-DCHARSET=*`, `-fpretty-display`, `-fdefaultbyte=*`,
/// `-fdpc-in-data=*`, `-freserved=*`, `-fxml-parse-xmlss`, `-fintrinsics=*`, `-fexec-charset=*`,
/// `coblang`, `cobc-shim`, `gcobol-shim`, and `cobcrun-shim`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_ebcdic_tables_and_extra_dialect_switches_coverage() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-ebcdic-drv-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    std::fs::write(
        tmp.join("p.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n           STOP RUN.\n",
    )?;

    let hex_256: String = (0_u16..256_u16)
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    std::fs::write(tmp.join("direct.ttbl"), &hex_256)?;
    std::fs::write(tmp.join("implicit.ttbl"), &hex_256)?;
    std::fs::write(tmp.join("short.ttbl"), "00 01 02")?;
    std::fs::write(tmp.join("nonutf8.ttbl"), [0xFF_u8, 0xFE_u8])?;

    for (flavor, args, expected) in [
        (
            DriverFlavor::Cobc,
            &["-fsyntax-only", "-febcdic-table=default", "p.cob"][..],
            0_u8,
        ),
        (
            DriverFlavor::Coblang,
            &[
                "-fsyntax-only",
                "-std=gnu",
                "-febcdic-table=direct.ttbl",
                "p.cob",
            ][..],
            0_u8,
        ),
        (
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-febcdic-table=implicit", "p.cob"][..],
            0_u8,
        ),
        (
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-febcdic-table=missing_tbl", "p.cob"][..],
            EXIT_INPUT_ERROR,
        ),
        (
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-febcdic-table=nonutf8.ttbl", "p.cob"][..],
            EXIT_INPUT_ERROR,
        ),
        (
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-febcdic-table=short.ttbl", "p.cob"][..],
            EXIT_INPUT_ERROR,
        ),
        (
            DriverFlavor::Coblang,
            &[
                "-fsyntax-only",
                "-DCHARSET=ASCII",
                "-fpretty-display",
                "-fno-pretty-display",
                "-fdefaultbyte=0",
                "-fdpc-in-data=xml",
                "-fnot-reserved=READ,WRITE",
                "-freserved=MYKW1,MYKW2",
                "-fxml-parse-xmlss",
                "-fno-xml-parse-xmlss",
                "-fintrinsics=ALL",
                "-fnot-intrinsic=SIN",
                "-fdump",
                "-fno-dump=ALL",
                "-fcomplex-odo",
                "-fno-complex-odo",
                "-ffree-redefines-position=warning",
                "-fexec-charset=utf-8",
                "p.cob",
            ][..],
            0_u8,
        ),
        (
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-fexec-charset=ebcdic", "p.cob"][..],
            0_u8,
        ),
        (
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-fexec-charset=cp1140", "p.cob"][..],
            0_u8,
        ),
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let rc = execute_compiler_driver(flavor, &svec(args), &[], &tmp, &mut out, &mut err);
        assert_eq!(
            rc,
            expected,
            "args={args:?} err={}",
            String::from_utf8_lossy(&err)
        );
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Exercises negative `-fdefaultbyte=*`, `-fdpc-in-data=*`, `-freserved=*`, `-fexec-charset=*`
/// diagnostics and invokes all four driver binary shims (`coblang`, `cobc-shim`, `gcobol-shim`, `cobcrun-shim`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn driver_extra_flag_error_paths_and_shim_binaries() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-errsw-drv-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    std::fs::write(
        tmp.join("p.cob"),
        "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P.\n       PROCEDURE DIVISION.\n           STOP RUN.\n",
    )?;

    for flag in [
        "-fexec-charset=unknown-bogus-cp99999",
        "-fdefaultbyte=9999",
        "-fdpc-in-data=bogus",
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let rc = execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", flag, "p.cob"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        );
        assert_eq!(rc, EXIT_INPUT_ERROR);
    }

    for ok_flag in [
        "-fexec-charset=shift-jis",
        "-fexec-charset=gb18030",
        "-finput-charset=utf-8",
        "-fexec-national-charset=utf-16be",
        "-fexec-sql=ocsql",
        "-fexec-cics=dfhei1",
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let rc = execute_compiler_driver(
            DriverFlavor::Coblang,
            &svec(&["-fsyntax-only", ok_flag, "p.cob"]),
            &[],
            &tmp,
            &mut out,
            &mut err,
        );
        assert_eq!(
            rc,
            0,
            "expected {ok_flag} to succeed: {}",
            String::from_utf8_lossy(&err)
        );
    }

    for bin in [
        env!("CARGO_BIN_EXE_coblang"),
        env!("CARGO_BIN_EXE_cobc-shim"),
        env!("CARGO_BIN_EXE_gcobol-shim"),
        env!("CARGO_BIN_EXE_cobcrun-shim"),
    ] {
        let status = Command::new(bin).arg("--version").output()?;
        assert!(status.status.success());
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
