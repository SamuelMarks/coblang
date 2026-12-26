//! Split test slice `part2` for `m10b_branch_closure`.

use super::*;

/// Closes `-D` operand/guard branches and `-std=*-strict`/`gcos` variants in `lib.rs`, plus
/// `-fdiagnostics-show-option` / `-fno-diagnostics-show-option` rendering in `cli_features.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn lib_d_std_and_cli_features_show_option_branches() -> Result<()> {
    assert!(parse_driver_args(DriverFlavor::Cobc, &svec(&["-D"])).is_err());
    let d_two = parse_driver_args(DriverFlavor::Cobc, &svec(&["-D", "FOO=1", "a.cob"]))?;
    assert!(d_two.extra_flags.iter().any(|f| f == "-DFOO=1"));
    let d_after_in = parse_driver_args(DriverFlavor::Cobc, &svec(&["first.cob", "-D", "b.cob"]))?;
    assert!(d_after_in.extra_flags.iter().any(|f| f == "-Db.cob"));
    assert!(parse_driver_args(DriverFlavor::Cobc, &svec(&["-D", "FOO=1"])).is_err());
    assert!(parse_driver_args(DriverFlavor::Cobc, &svec(&["-D", "DEF.VAL"])).is_err());
    for sole_src in ["sole.cbl", "sole.cpy", "sole.pco"] {
        let guarded = parse_driver_args(DriverFlavor::Cobc, &svec(&["-D", sole_src]))?;
        assert_eq!(guarded.inputs, vec![String::from(sole_src)]);
    }
    for std_val in ["ibm-strict", "gcos", "gcos-strict"] {
        let p_std = parse_driver_args(DriverFlavor::Cobc, &svec(&["-std", std_val, "a.cob"]))?;
        assert_ne!(p_std.extra_flags, Vec::<String>::new());
    }

    let tmp = std::env::temp_dir().join(format!("coblang-10b-showopt-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("p.cob"), format!("       DISPLAY 'A'.{LF}"))?;
    let sp = SourceSpan::new(
        fid,
        ByteOffset::new(7),
        ByteLength::new(7),
        ExpansionId::ROOT,
    );
    let mut wp = WarningPolicy::new();
    wp.apply_cli_flag("-Wextra")?;
    wp.apply_cli_flag("-Werror=obsolete")?;
    let mut sink = DiagnosticSink::new(wp, 10);
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(sp),
        String::from("plain error"),
    ));
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::DialectExtension,
        Some(sp),
        String::from("ext msg"),
    ));
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0002Obsolete,
        WarningGroup::Obsolete,
        Some(sp),
        String::from("obs msg"),
    ));
    let p_opt = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&[
            "-fno-diagnostics-show-option",
            "-fdiagnostics-show-option",
            "p.cob",
        ]),
    )?;
    let rendered = render_diagnostics_with_caret(&p_opt, &sm, &sink, &tmp, None)?;
    assert!(rendered.contains("[-Wdialect]"));
    assert!(rendered.contains("[-Werror=obsolete]"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes warning/dialect/ec/generic `-f` switches, `>>DISPLAY`, lexical-only empty units, and
/// `PROCEDURE DIVISION RETURNING OMITTED` on `-x` in `pipeline.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_switches_cdf_display_and_returning_omitted_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe5a-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let disp_src = format!(
        "       >>DISPLAY 'CDF_HELLO'{LF}       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. PDISP.{LF}       PROCEDURE DIVISION.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("disp.cob"), disp_src.as_bytes())?;
    for mode_flag in ["-C", "-E", "-fsyntax-only", "-c"] {
        let (rc, out, err) = run_drv(DriverFlavor::Cobc, &[mode_flag, "disp.cob"], &[], &tmp);
        assert_eq!(rc, 0, "mode={mode_flag} err={err}");
        assert!(out.contains("CDF_HELLO"));
    }

    let (rc_sw, _, err_sw) = run_drv(
        DriverFlavor::Cobc,
        &[
            "-fsyntax-only",
            "-Wno-dialect",
            "-Wno-all",
            "-Wunsupported",
            "-Werror=unsupported",
            "-Wno-unsupported",
            "-fdefault-file-colseq=native",
            "-fdiagnostics-show-option",
            "-fec=all",
            "-fec=size",
            "-fec=ec-size-overflow",
            "-fno-ec=size-truncation",
            "-fec=size-zero-divide",
            "-fno-ec=size-exponentiation",
            "-fno-trunc",
            "-fmemory-check=pointer",
            "-fcallfh=MYFH",
            "-fcallfh=",
            "-fno-remove-unreachable",
            "-fremove-unreachable",
            "disp.cob",
        ],
        &[],
        &tmp,
    );
    assert_eq!(rc_sw, 0, "err={err_sw}");
    assert_ne!(
        run_drv(
            DriverFlavor::Cobc,
            &["-fsyntax-only", "-fdefault-file-colseq=bogus", "disp.cob"],
            &[],
            &tmp
        )
        .0,
        0
    );

    let lex_empty = format!(">>IF 0 = 1{LF}{DQ}1234{DQ}-{LF}{DQ}56{DQ}{LF}>>END-IF{LF}");
    std::fs::write(tmp.join("lex_empty.cob"), lex_empty.as_bytes())?;
    for mf in ["-fsyntax-only", "-c"] {
        let (rc_l, _, err_l) = run_drv(
            DriverFlavor::Cobc,
            &[mf, "-free", "-fliteral-length=4", "lex_empty.cob"],
            &[],
            &tmp,
        );
        assert_ne!(rc_l, 0);
        assert!(err_l.contains("PROGRAM-ID"));
    }

    let ret_omit = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. RETOMIT.{LF}       PROCEDURE DIVISION RETURNING OMITTED.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("ret_omit.cob"), ret_omit.as_bytes())?;
    let _ignored = run_drv(DriverFlavor::Cobc, &["-x", "ret_omit.cob"], &[], &tmp);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `c_source_defines_main`, `any_c_companion_defines_main`, `!has_c_main`, and
/// `stage_runtime_ctor_shim_if_needed` (`-fcallfh=` / `-fimplicit-init`) in `pipeline.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_c_main_scanner_and_ctor_shim_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe5b-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let sub_cob = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. SUB5B.{LF}       PROCEDURE DIVISION.{LF}           GOBACK.{LF}"
    );
    std::fs::write(tmp.join("sub.cob"), sub_cob.as_bytes())?;

    let sq = '\'';
    let bs = '\\';
    let rich_c = format!(
        "// line comment{LF}/* block * comment */{LF}int _div = 4 / 2;{LF}const char *s = {DQ}esc {bs}{DQ} main() {{}}{DQ};{LF}char ch = {sq}{bs}{sq}{sq};{LF}int main (int (argc), char **(argv)) ;{LF}int _helper_fn(void) {{ int inner = 1; return inner; }}{LF}// eof comment without lf"
    );
    std::fs::write(tmp.join("rich_no_main.c"), rich_c.as_bytes())?;
    let (rc_rich, _, err_rich) = run_drv(DriverFlavor::Cobc, &["-c", "rich_no_main.c"], &[], &tmp);
    assert_eq!(rc_rich, 0, "err={err_rich}");

    std::fs::write(tmp.join("var_main.c"), format!("int main;{LF}"))?;
    assert_eq!(
        run_drv(DriverFlavor::Cobc, &["-c", "var_main.c"], &[], &tmp).0,
        0
    );
    for (fname, bad_c) in [
        ("unterm_cmt.c", "/* unclosed block"),
        ("unterm_str.c", "\"unclosed str"),
        ("unterm_main.c", "int main(int a"),
    ] {
        std::fs::write(tmp.join(fname), bad_c.as_bytes())?;
        assert_ne!(run_drv(DriverFlavor::Cobc, &["-c", fname], &[], &tmp).0, 0);
    }

    std::fs::write(
        tmp.join("real_c_main.c"),
        format!("int main(void) {{ return 0; }}{LF}"),
    )?;
    let (rc_cm, _, err_cm) = run_drv(
        DriverFlavor::Cobc,
        &["-x", "-o", "cmain_app", "real_c_main.c", "sub.cob"],
        &[],
        &tmp,
    );
    assert_eq!(rc_cm, 0, "err={err_cm}");

    std::fs::write(
        tmp.join("fh_impl.c"),
        format!("int _my_fh1(unsigned char *a, void *b) {{ (void)a; (void)b; return 0; }}{LF}"),
    )?;
    for ctor_flags in [
        &["-m", "-fcallfh=", "sub.cob"][..],
        &["-m", "-fcallfh=EXTFH", "sub.cob"][..],
        &["-m", "-fcallfh=COB_EXTFH", "sub.cob"][..],
        &["-m", "-fcallfh=9bad", "sub.cob"][..],
        &["-m", "-fcallfh=a-bad", "sub.cob"][..],
        &[
            "-m",
            "-fcallfh=_fh1",
            "-fcallfh=",
            "-fimplicit-init",
            "-fno-implicit-init",
            "sub.cob",
        ][..],
        &["-m", "-fcallfh=\"'_my_fh1'\"", "fh_impl.c", "sub.cob"][..],
        &["-m", "-fimplicit-init", "sub.cob"][..],
    ] {
        let (ctor_code, _, ctor_diag) = run_drv(DriverFlavor::Cobc, ctor_flags, &[], &tmp);
        assert_eq!(ctor_code, 0, "flags={ctor_flags:?} err={ctor_diag}");
    }
    assert_ne!(
        run_drv(
            DriverFlavor::Cobc,
            &[
                "-m",
                "-fimplicit-init",
                "-A",
                "-invalid-cc-flag-xyz",
                "sub.cob"
            ],
            &[],
            &tmp
        )
        .0,
        0
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
