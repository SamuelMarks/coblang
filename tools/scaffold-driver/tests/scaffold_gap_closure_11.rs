//! Targeted 100.00% function, line, and branch gap-closure tests for `coblang-scaffold-driver`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::fmt::Write as _;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DriverFlavor, ExpansionId, FileId, Result, SourceSpan,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, SourceMap, WarningGroup, WarningPolicy,
};
use coblang_scaffold_driver::cli_features::render_diagnostics_with_caret;
use coblang_scaffold_driver::{
    execute_compiler_driver, execute_compiler_driver_typed, parse_driver_args,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Converts `&[&str]` to `Vec<String>`.
///
/// # Arguments
///
/// * `items` - Test `&[&str]` items argument.
#[must_use]
fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| String::from(*s)).collect()
}

/// Closes remaining CLI flag (`--debug`, `-fec=data`, `-fdump=*`, `-ffast-compare`) and codegen
/// `frontend_source_to_hir` `?` error propagation branches in `pipeline.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn close_pipeline_fdump_fast_compare_and_codegen_frontend_err() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-scaf-gap11-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. GAP11.{LF}       PROCEDURE DIVISION.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("gap11.cob"), src.as_bytes())?;

    let args = svec(&[
        "-fsyntax-only",
        "--debug",
        "-fec=data",
        "-fno-ec=data-incompatible",
        "-fno-dump=ws",
        "-fdump=",
        "-fno-dump=ws,",
        "-fdump=ws,,ls",
        "-fno-dump=ls",
        "-fno-dump=ws",
        "-fdump=ws,all",
        "-fno-fast-compare",
        "-ffast-compare",
        "gap11.cob",
    ]);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc = execute_compiler_driver(DriverFlavor::Cobc, &args, &[], &tmp, &mut out, &mut err);
    assert_eq!(rc, 0, "err={}", String::from_utf8_lossy(&err));

    let d_cob_args = svec(&["-fsyntax-only", "-D", "gap11.cob"]);
    let rc_dcob = execute_compiler_driver(
        DriverFlavor::Cobc,
        &d_cob_args,
        &[],
        &tmp,
        &mut out,
        &mut err,
    );
    assert_eq!(rc_dcob, 0, "err={}", String::from_utf8_lossy(&err));

    // Trigger `frontend_source_to_hir(...) ?` inside `run_codegen_mode` (`-c`) via an unwritable `-t=` listing path.
    let err_args = svec(&["-c", "-t=no_such_subdir_gap11/out.lst", "gap11.cob"]);
    assert!(
        execute_compiler_driver_typed(DriverFlavor::Cobc, &err_args, &[], &tmp, &mut out, &mut err)
            .is_err()
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Invokes `execute_compiler_driver` with `DriverFlavor::Cobc` and returns `(exit_code, stderr)`.
///
/// # Arguments
///
/// * `args` - Test `&[&str]` args argument.
/// * `cwd` - Test `&Path` cwd argument.
#[must_use]
fn run_cobc(args: &[&str], cwd: &Path) -> (u8, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc = execute_compiler_driver(
        DriverFlavor::Cobc,
        &svec(args),
        &[],
        cwd,
        &mut out,
        &mut err,
    );
    (rc, String::from_utf8_lossy(&err).into_owned())
}

/// Closes all `cobc` missing-newline (`-Wmissing-newline` / `-Wno-missing-newline` / `-Werror`)
/// and `W0005SourceLayout` non-missing-newline CLI diagnostic branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn close_cobc_missing_newline_and_caret_window_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-scaf-nl11-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let nonl_prog = format!(
        "       IDENTIFICATION DIVISION.                                          OVER72{LF}       PROGRAM-ID. NONL.{LF}       PROCEDURE DIVISION.{LF}           STOP RUN."
    );
    std::fs::write(tmp.join("nonl_prog.cob"), nonl_prog.as_bytes())?;

    let (rc_def, err_def_s) = run_cobc(&["-fsyntax-only", "nonl_prog.cob"], &tmp);
    assert_eq!(rc_def, 0);
    assert!(
        err_def_s.contains(
            "nonl_prog.cob:5: warning: line not terminated by a newline [-Wmissing-newline]"
        ),
        "unexpected err_def={err_def_s}"
    );

    let (rc_werr, err_werr_s) = run_cobc(
        &[
            "-fsyntax-only",
            "-Werror",
            "-fdiagnostics-show-caret",
            "nonl_prog.cob",
        ],
        &tmp,
    );
    assert_ne!(rc_werr, 0);
    assert!(
        err_werr_s.contains(
            "nonl_prog.cob:5: error: line not terminated by a newline [-Werror=missing-newline]"
        ),
        "unexpected err_werr={err_werr_s}"
    );

    let (rc_wno, err_wno) = run_cobc(
        &[
            "-fsyntax-only",
            "-Wno-column-overflow",
            "-Wno-missing-newline",
            "nonl_prog.cob",
        ],
        &tmp,
    );
    assert_eq!(rc_wno, 0);
    assert!(err_wno.is_empty(), "expected empty stderr, got={err_wno}");

    let (rc_re, err_re) = run_cobc(
        &[
            "-fsyntax-only",
            "-Wno-column-overflow",
            "-Wno-missing-newline",
            "-Wmissing-newline",
            "nonl_prog.cob",
        ],
        &tmp,
    );
    assert_eq!(rc_re, 0);
    assert!(err_re.contains("[-Wmissing-newline]"));

    let (rc_wall, wall_s) = run_cobc(&["-fsyntax-only", "-Wall", "nonl_prog.cob"], &tmp);
    assert_eq!(rc_wall, 0);
    assert_eq!(
        wall_s.matches("line not terminated by a newline").count(),
        1
    );

    std::fs::write(tmp.join("nonl_comment.cob"), b"      * COMMENT ONLY")?;
    let (rc_cmt, cmt_s) = run_cobc(
        &[
            "-fsyntax-only",
            "-fdiagnostics-show-caret",
            "nonl_comment.cob",
        ],
        &tmp,
    );
    assert_ne!(rc_cmt, 0);
    assert!(cmt_s.contains("nonl_comment.cob:1: warning: line not terminated by a newline"));
    assert!(cmt_s.contains("nonl_comment.cob:2: error: PROGRAM-ID header missing"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes direct `render_diagnostics_with_caret` empty-`SourceMap` and multi-diagnostic `min_start`
/// (`start <= end` and `start > end`) caret window branches in `cli_features.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn close_caret_window_and_empty_sourcemap_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-scaf-cw11-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let parsed_caret = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-fsyntax-only", "-fdiagnostics-show-caret", "x.cob"]),
    )?;

    let empty_sm = SourceMap::with_limits(8, 4096, 8);
    let mut empty_sink = DiagnosticSink::new(WarningPolicy::new(), 16);
    empty_sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        WarningGroup::ColumnOverflow,
        None,
        String::from("line not terminated by a newline"),
    ));
    empty_sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        None,
        String::from("PROGRAM-ID header missing"),
    ));
    let rendered_empty_sm = render_diagnostics_with_caret(
        &parsed_caret,
        &empty_sm,
        &empty_sink,
        &tmp,
        Some(("x.cob", 1)),
    )?;
    assert!(rendered_empty_sm.contains("x.cob:1: error: PROGRAM-ID header missing"));

    let mut ten_sm = SourceMap::with_limits(8, 4096, 8);
    let mut ten_src = String::new();
    for n in 1..=10 {
        let _ignored = write!(ten_src, "line{n:02}{LF}");
    }
    let ten_fid = ten_sm.add_file(String::from("ten.cob"), ten_src)?;
    let mut ten_sink = DiagnosticSink::new(WarningPolicy::new(), 16);
    ten_sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        WarningGroup::ColumnOverflow,
        Some(SourceSpan::new(
            ten_fid,
            ByteOffset::new(7),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("first diag on line 2"),
    ));
    ten_sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        WarningGroup::ColumnOverflow,
        Some(SourceSpan::new(
            ten_fid,
            ByteOffset::new(49),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("second diag on line 8"),
    ));
    let rendered_ten =
        render_diagnostics_with_caret(&parsed_caret, &ten_sm, &ten_sink, &tmp, None)?;
    assert!(rendered_ten.contains("[-Wcolumn-overflow]"));
    assert!(rendered_ten.contains("line02"));
    assert!(rendered_ten.contains("line08"));

    let mut one_sm = SourceMap::with_limits(8, 4096, 8);
    let one_fid: FileId = one_sm.add_file(String::from("one.cob"), String::from("only1"))?;
    let sp0 = SourceSpan::new(
        one_fid,
        ByteOffset::new(0),
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mut one_sink = DiagnosticSink::new(WarningPolicy::new(), 16);
    one_sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        WarningGroup::ColumnOverflow,
        Some(sp0),
        String::from("diag on line 1"),
    ));
    one_sink.emit(Diagnostic::warning(
        DiagnosticCode::W0005SourceLayout,
        WarningGroup::ColumnOverflow,
        Some(sp0),
        String::from("line not terminated by a newline"),
    ));
    let rendered_one =
        render_diagnostics_with_caret(&parsed_caret, &one_sm, &one_sink, &tmp, None)?;
    assert!(rendered_one.contains("one.cob:2: warning: line not terminated by a newline"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `CONTINUE AFTER` table emission and `-fcallfh` / `-fno-callfh` reset branches in
/// `stage_runtime_ctor_shim_if_needed`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn close_ctor_shim_continue_after_and_callfh_reset_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-scaf-ctor11-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let ca_src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. CAPROG.{LF}       PROCEDURE DIVISION.{LF}           CONTINUE AFTER 0 SECONDS.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("ca_prog.cob"), ca_src.as_bytes())?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc_exe = execute_compiler_driver(
        DriverFlavor::Cobc,
        &svec(&[
            "-x",
            "-fcallfh=MY_MISSING_FH",
            "-fcallfh=",
            "-o",
            "ca_app",
            "ca_prog.cob",
        ]),
        &[],
        &tmp,
        &mut out,
        &mut err,
    );
    assert_eq!(rc_exe, 0, "err={}", String::from_utf8_lossy(&err));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
