//! Final branch-closure tests for `runtime_conf.rs`, `cli_features.rs`, and `pipeline.rs`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::fmt::Write as _;
use std::io::Cursor;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DriverFlavor, ExpansionId, FileId, Result, SourceSpan,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticNote, DiagnosticSink, ExpansionKind, SourceMap,
    WarningGroup, WarningPolicy,
};
use coblang_pp::{PpToken, PpTokenKind, SpacingHint};
use coblang_scaffold_driver::cli_features::{
    collect_ordered_copybooks, render_diagnostics_with_caret, strip_call_convention_modifiers,
    validate_c_include_headers, write_dependency_rules,
};
use coblang_scaffold_driver::runtime_conf::{
    REQUIRED_COMPILER_CONF_KEYS, evaluate_runtime_config, prevalidate_compiler_conf,
};
use coblang_scaffold_driver::{
    DependencyEmissionMode, DependencyOutputSpec, LinkBindingMode, execute_cobcrun_driver,
    execute_compiler_driver, execute_compiler_driver_with_stdin, parse_driver_args,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Double-quote character (`0x22`).
const DQ: char = '\u{0022}';

/// Converts `&[&str]` to `Vec<String>`.
///
/// # Arguments
///
/// * `items` - String slices to convert.
fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| String::from(*s)).collect()
}

/// Runs `execute_compiler_driver` and returns `(exit_code, stdout, stderr)`.
///
/// # Arguments
///
/// * `flavor` - Driver personality.
/// * `args` - CLI arguments.
/// * `env_vars` - Environment overrides.
/// * `cwd` - Working directory.
fn run_drv(
    flavor: DriverFlavor,
    args: &[&str],
    env_vars: &[(&str, &str)],
    cwd: &Path,
) -> (u8, String, String) {
    let owned_args = svec(args);
    let owned_env: Vec<(String, String)> = env_vars
        .iter()
        .map(|(k, v)| (String::from(*k), String::from(*v)))
        .collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = execute_compiler_driver(flavor, &owned_args, &owned_env, cwd, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap_or_default(),
        String::from_utf8(err).unwrap_or_default(),
    )
}

/// Closes all remaining branches in `runtime_conf.rs` (complete custom `.conf`, `COB_CONFIG_DIR`
/// builtin probing, `split_include_directive` edges, absolute path loading, and `.cfg` env edges).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_conf_remaining_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-rc3-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let cfg_dir = tmp.join("cfgdir");
    std::fs::create_dir_all(&cfg_dir)?;

    let mut full_conf = format!("include_not_kw: 1{LF}include {DQ}{DQ}{LF}");
    for k in REQUIRED_COMPILER_CONF_KEYS {
        let _ignored = writeln!(full_conf, "{k}: yes");
    }
    let abs_conf = tmp.join("complete_custom.conf");
    std::fs::write(&abs_conf, full_conf.as_bytes())?;
    let mut err = Vec::new();
    assert!(prevalidate_compiler_conf(
        &abs_conf.to_string_lossy(),
        &tmp,
        None,
        true,
        &mut err
    ));

    // Builtin preset probing with Some(cfg_dir): missing in both -> false, in cwd -> true, in cfg_dir -> true.
    assert!(!prevalidate_compiler_conf(
        "default.conf",
        &tmp,
        Some(&cfg_dir),
        true,
        &mut err
    ));
    std::fs::write(tmp.join("default.conf"), format!("# cwd preset{LF}"))?;
    assert!(prevalidate_compiler_conf(
        "default.conf",
        &tmp,
        Some(&cfg_dir),
        true,
        &mut err
    ));
    std::fs::write(cfg_dir.join("default.conf"), format!("# cfgdir preset{LF}"))?;
    assert!(prevalidate_compiler_conf(
        "default.conf",
        &tmp,
        Some(&cfg_dir),
        true,
        &mut err
    ));

    // evaluate_runtime_config env branches: empty COB_CONFIG_DIR, valid dir COB_CONFIG_DIR,
    // empty COB_RUNTIME_CONFIG, invalid COB_PHYSICAL_CANCEL, bare `includeif` in .cfg, `setenv =v`.
    std::fs::write(tmp.join("incif_err.cfg"), format!("includeif{LF}"))?;
    assert!(evaluate_runtime_config(Some("incif_err.cfg"), &[], &tmp, &mut err).is_none());

    std::fs::write(tmp.join("setenv_empty_k.cfg"), format!("setenv =val{LF}"))?;
    assert!(evaluate_runtime_config(Some("setenv_empty_k.cfg"), &[], &tmp, &mut err).is_none());

    let ok_env1 = evaluate_runtime_config(
        None,
        &[
            (String::from("COB_CONFIG_DIR"), String::new()),
            (String::from("COB_RUNTIME_CONFIG"), String::new()),
            (
                String::from("COB_PHYSICAL_CANCEL"),
                String::from("invalid_bool"),
            ),
        ],
        &tmp,
        &mut err,
    );
    assert!(ok_env1.is_some());

    let ok_env2 = evaluate_runtime_config(
        None,
        &[(String::from("COB_CONFIG_DIR"), String::from("cfgdir"))],
        &tmp,
        &mut err,
    );
    assert!(ok_env2.is_some());

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Builds a dummy [`PpToken`] for unit tests.
///
/// # Arguments
///
/// * `text` - Token text.
/// * `kind` - Token classification.
fn mk_tok(text: &str, kind: PpTokenKind) -> PpToken {
    PpToken {
        kind,
        text: String::from(text),
        span: SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        ),
        spacing: SpacingHint::Space,
        zone: coblang_pp::MarginZone::AreaB,
    }
}

/// Closes remaining branches in `cli_features.rs` (unclosed brace header, arity mismatch, `Z"..."`
/// quotes, and trailing `CALL`/`CALL STATIC`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_remaining_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf4-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let spec_md = DependencyOutputSpec {
        mode: DependencyEmissionMode::SideEffectMd,
        output_file: None,
        targets: Vec::new(),
        emit_phony_targets: false,
        assume_missing_generated: false,
    };
    let mut out = Vec::new();
    write_dependency_rules(
        &spec_md,
        None,
        Some("prog.cob"),
        &format!("prog.o: prog.cob{LF}"),
        &tmp,
        &mut out,
    )?;
    assert!(tmp.join("prog.d").is_file());

    let mut toks1 = vec![
        mk_tok("CALL", PpTokenKind::Word),
        mk_tok(&format!("{DQ}c_one{DQ}"), PpTokenKind::StringLiteral),
        mk_tok("USING", PpTokenKind::Word),
        mk_tok("SIZE", PpTokenKind::Word),
        mk_tok("4", PpTokenKind::Word),
        mk_tok("A", PpTokenKind::Word),
        mk_tok(".", PpTokenKind::Period),
        mk_tok("CALL", PpTokenKind::Word),
        mk_tok("Z'raw'", PpTokenKind::StringLiteral),
        mk_tok(".", PpTokenKind::Period),
        mk_tok("CALL", PpTokenKind::Word),
    ];
    let _ignored = strip_call_convention_modifiers(&mut toks1);
    let mut toks2 = vec![
        mk_tok("CALL", PpTokenKind::Word),
        mk_tok("STATIC", PpTokenKind::Word),
    ];
    assert_eq!(
        strip_call_convention_modifiers(&mut toks2),
        Vec::<String>::new()
    );

    let mut stderr = Vec::new();
    let p_missing_hdr = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["--include=missing_10b.h", "a.cob"]),
    )?;
    assert!(!validate_c_include_headers(
        &p_missing_hdr,
        &toks1,
        &tmp,
        "cobc",
        &mut stderr
    ));

    std::fs::write(tmp.join("unclosed.h"), format!("struct S {{{LF}"))?;
    let p_unclosed = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["--include=unclosed.h", "a.cob"]),
    )?;
    assert!(!validate_c_include_headers(
        &p_unclosed,
        &toks1,
        &tmp,
        "cobc",
        &mut stderr
    ));

    std::fs::write(
        tmp.join("arity.h"),
        format!("void c_one(int a, int b);{LF}"),
    )?;
    let mut p_sel = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-K", "c_one", "--include=arity.h", "a.cob"]),
    )?;
    assert_eq!(p_sel.link_binding, LinkBindingMode::SelectiveStatic);
    assert!(!validate_c_include_headers(
        &p_sel,
        &toks1,
        &tmp,
        "cobc",
        &mut stderr
    ));
    p_sel.link_binding = LinkBindingMode::DefaultDynamic;
    p_sel.static_entries.clear();
    assert!(validate_c_include_headers(
        &p_sel,
        &toks1,
        &tmp,
        "cobc",
        &mut stderr
    ));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes expansion backtrace and copybook message edge branches in `cli_features.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_expansion_and_copybook_msg_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf5a-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mut sm = SourceMap::new();
    let abs_main_path = tmp
        .join("abs_virtual")
        .join("main.cob")
        .to_string_lossy()
        .into_owned();
    let f_main = sm.add_file(
        abs_main_path,
        format!(
            "       COPY 'A.CPY'.{LF}       COPY 'B.CPY' OF {DQ}{DQ}.{LF}       COPY 'C.CPY' IN{LF}"
        ),
    )?;
    let f_empty = sm.add_file(String::from("empty.cob"), String::new())?;
    let call_sp = SourceSpan::new(
        f_main,
        ByteOffset::new(7),
        ByteLength::new(12),
        ExpansionId::ROOT,
    );
    let exp_id = sm.record_expansion(ExpansionId::ROOT, call_sp, ExpansionKind::Copybook)?;
    let exp_sp = SourceSpan::new(f_main, ByteOffset::new(7), ByteLength::new(4), exp_id);

    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 20);
    for sp in [
        Some(exp_sp),
        Some(SourceSpan::new(
            f_main,
            ByteOffset::new(28),
            ByteLength::new(4),
            ExpansionId::ROOT,
        )),
        Some(SourceSpan::new(
            f_main,
            ByteOffset::new(56),
            ByteLength::new(4),
            ExpansionId::ROOT,
        )),
        Some(SourceSpan::new(
            f_empty,
            ByteOffset::new(0),
            ByteLength::new(0),
            ExpansionId::ROOT,
        )),
        None,
    ] {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0001Preprocessor,
            sp,
            String::from("cannot find copybook `X.CPY`: No such file or directory"),
        ));
    }

    let p_cobc = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-fdiagnostics-absolute-paths",
            "-fdiagnostics-show-caret",
            "main.cob",
        ]),
    )?;
    assert!(render_diagnostics_with_caret(&p_cobc, &sm, &sink, &tmp, None)?.contains("note:"));
    let p_coblang = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-fdiagnostics-show-caret", "main.cob"]),
    )?;
    assert!(render_diagnostics_with_caret(&p_coblang, &sm, &sink, &tmp, None)?.contains("note:"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes empty `SourceMap` and out-of-bounds `FileId`/`ByteOffset` error propagation in `cli_features.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_span_lookup_error_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf5b-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mut sm = SourceMap::new();
    let f_main = sm.add_file(
        String::from("main.cob"),
        format!("       COPY 'A.CPY'.{LF}"),
    )?;
    let call_sp = SourceSpan::new(
        f_main,
        ByteOffset::new(7),
        ByteLength::new(12),
        ExpansionId::ROOT,
    );
    let p_cobc = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-fdiagnostics-show-caret", "main.cob"]),
    )?;

    let sm_zero = SourceMap::new();
    let mut sink_eof = DiagnosticSink::new(WarningPolicy::new(), 4);
    sink_eof.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        None,
        String::from("PROGRAM-ID header missing"),
    ));
    let _ignored =
        render_diagnostics_with_caret(&p_cobc, &sm_zero, &sink_eof, &tmp, Some(("z.cob", 1)))?;

    let mut sink_bad1 = DiagnosticSink::new(WarningPolicy::new(), 4);
    sink_bad1.emit(Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(SourceSpan::new(
            FileId::new(99),
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("cannot find copybook `X.CPY`: err"),
    ));
    assert!(render_diagnostics_with_caret(&p_cobc, &sm, &sink_bad1, &tmp, None).is_err());

    let mut d_note_bad = Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(SourceSpan::new(
            f_main,
            ByteOffset::new(9999),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("cannot find copybook `X.CPY`: err"),
    );
    let mut s_off = DiagnosticSink::new(WarningPolicy::new(), 4);
    s_off.emit(d_note_bad.clone());
    assert!(render_diagnostics_with_caret(&p_cobc, &sm, &s_off, &tmp, None).is_err());

    let mut sink_bad2 = DiagnosticSink::new(WarningPolicy::new(), 4);
    d_note_bad.primary_span = Some(call_sp);
    d_note_bad.notes.push(DiagnosticNote {
        span: Some(SourceSpan::new(
            FileId::new(99),
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        message: String::from("bad note"),
    });
    sink_bad2.emit(d_note_bad);
    assert!(render_diagnostics_with_caret(&p_cobc, &sm, &sink_bad2, &tmp, None).is_err());

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes pipeline IO-blocker error propagation across `-M`, `-MD`, `-C`, `-S`, `--emit-mlir*`, and `--emit-llvm`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_io_blocker_and_conf_error_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe2a-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P10B2A.{LF}       PROCEDURE DIVISION.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("p2.cob"), src.as_bytes())?;
    std::fs::write(tmp.join("blocker"), b"file")?;

    for (flv, flags) in [
        (
            DriverFlavor::Cobc,
            &["-M", "-MF", "blocker/d.d", "p2.cob"][..],
        ),
        (
            DriverFlavor::Cobc,
            &["-c", "-MD", "-MF", "blocker/d.d", "p2.cob"][..],
        ),
        (
            DriverFlavor::Cobc,
            &["--emit-mlir", "-o", "blocker/m.mlir", "p2.cob"][..],
        ),
        (
            DriverFlavor::Cobc,
            &["--emit-mlir-llvm", "-o", "blocker/m.mlir", "p2.cob"][..],
        ),
        (
            DriverFlavor::Coblang,
            &["--emit-llvm", "-o", "blocker/m.ll", "p2.cob"][..],
        ),
        (
            DriverFlavor::Cobc,
            &["-C", "-o", "blocker/p2.c", "p2.cob"][..],
        ),
        (
            DriverFlavor::Cobc,
            &["-S", "-o", "blocker/p2.s", "p2.cob"][..],
        ),
    ] {
        assert_ne!(run_drv(flv, flags, &[], &tmp).0, 0);
    }

    std::fs::write(
        tmp.join("bad_val.conf"),
        format!("include {DQ}default.conf{DQ}{LF}tab-width: not_a_num{LF}"),
    )?;
    assert_ne!(
        run_drv(
            DriverFlavor::Cobc,
            &["-fsyntax-only", "-conf=bad_val.conf", "p2.cob"],
            &[],
            &tmp
        )
        .0,
        0
    );
    assert_ne!(
        run_drv(
            DriverFlavor::Cobc,
            &[
                "-fsyntax-only",
                "-faccept-display-extensions=bogus",
                "p2.cob"
            ],
            &[],
            &tmp
        )
        .0,
        0
    );
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &[
                "-fsyntax-only",
                "-fodoslide",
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
                "p2.cob",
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

/// Closes `COB_CONFIG_DIR` `.conf` loading, multi-section `-fgen-c-labels`, UDF, and scratch-object cleanup.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_cfgdir_labels_udf_and_cleanup_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe2b-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let cfg_dir = tmp.join("cfgdir");
    std::fs::create_dir_all(&cfg_dir)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       FUNCTION-ID. FN10B.{LF}       DATA DIVISION.{LF}       LINKAGE SECTION.{LF}       01 R PIC 9.{LF}       PROCEDURE DIVISION RETURNING R.{LF}           MOVE 1 TO R.{LF}           GOBACK.{LF}       END FUNCTION FN10B.{LF}       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P10B2.{LF}       PROCEDURE DIVISION.{LF}       INIT-PARA.{LF}           DISPLAY 'P2'.{LF}       S1 SECTION.{LF}       P1.{LF}           CONTINUE.{LF}       S2 SECTION.{LF}       P2.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("p2.cob"), src.as_bytes())?;
    std::fs::write(tmp.join("empty.cob"), b"")?;
    std::fs::write(
        tmp.join("bad_copy.cob"),
        format!("       COPY 'NOPE10B.CPY'.{LF}"),
    )?;

    std::fs::write(cfg_dir.join("sub_inc.conf"), format!("tab-width: 8{LF}"))?;
    std::fs::write(
        tmp.join("top_cwd.conf"),
        format!("include {DQ}sub_inc.conf{DQ}{LF}includeif {DQ}opt_none.conf{DQ}{LF}"),
    )?;
    let (rc_cfgd, _, err_cfgd) = run_drv(
        DriverFlavor::Coblang,
        &[
            "-C",
            "-fgen-c-labels",
            "-save-temps=st/",
            "-conf=top_cwd.conf",
            "-fbinary-byteorder=native",
            "-fbinary-size=1-2-4-8",
            "-fpretty-display",
            "-fno-pretty-display",
            "-fconstant-folding",
            "-fno-constant-folding",
            "-fxml-parse-xmlss",
            "-fno-xml-parse-xmlss",
            "-frelax-syntax-check",
            "-fcomment-paragraphs=ok",
            "p2.cob",
        ],
        &[
            ("COB_CONFIG_DIR", "cfgdir"),
            ("COB_COPY_DIR", "."),
            ("COB_COPY_LIB_MYL", "."),
        ],
        &tmp,
    );
    assert_eq!(rc_cfgd, 0, "err={err_cfgd}");
    assert_eq!(
        run_drv(
            DriverFlavor::Coblang,
            &["-fsyntax-only", "-conf=sub_inc.conf", "p2.cob"],
            &[("COB_CONFIG_DIR", "cfgdir")],
            &tmp
        )
        .0,
        0
    );
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &["-fsyntax-only", "-conf=ibm.conf", "p2.cob"],
            &[],
            &tmp
        )
        .0,
        0
    );

    let _ignored = run_drv(DriverFlavor::Cobc, &["-c", "empty.cob"], &[], &tmp);
    let _ignored = run_drv(
        DriverFlavor::Cobc,
        &["-c", "-t", "bc.lst", "bad_copy.cob"],
        &[],
        &tmp,
    );
    std::fs::write(
        tmp.join("helper.c"),
        format!("int h10b(void) {{ return 0; }}{LF}"),
    )?;
    let _ignored = run_drv(
        DriverFlavor::Cobc,
        &["-x", "helper.c", "bad_copy.cob", "p2.cob"],
        &[],
        &tmp,
    );

    std::fs::write(tmp.join("run.cfg"), format!("physical_cancel false{LF}"))?;
    let mut co = Vec::new();
    let mut ce = Vec::new();
    let _ignored = execute_cobcrun_driver(
        &svec(&["run.cfg", "MISSING_MOD"]),
        &[],
        &tmp,
        &mut co,
        &mut ce,
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `runtime_conf.rs` quoted empty `setenv` key and all remaining `cli_features.rs` branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_conf_and_cli_features_final_micro_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf6-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let cwd_sub = tmp.join("cwd_sub");
    let empty_inc = cwd_sub.join("empty_inc");
    let real_inc = cwd_sub.join("real_inc");
    std::fs::create_dir_all(&empty_inc)?;
    std::fs::create_dir_all(&real_inc)?;

    // runtime_conf.rs L751: quoted whitespace before '=' yields empty `ek.trim()`.
    let mut err = Vec::new();
    std::fs::write(
        tmp.join("ek_empty.cfg"),
        format!("setenv {DQ} =val{DQ}{LF}"),
    )?;
    assert!(evaluate_runtime_config(Some("ek_empty.cfg"), &[], &tmp, &mut err).is_none());

    // collect_ordered_copybooks: existing file outside `cwd_sub` (`cf.strip_prefix(cc)` -> Err) + `""` (`clean.is_empty()`).
    let ext_real = tmp.join("OUTSIDE.CPY");
    std::fs::write(&ext_real, format!("01 X.{LF}"))?;
    let mut sm_cb = SourceMap::new();
    let r_id = sm_cb.add_file(String::from("main.cob"), format!("ID.{LF}"))?;
    let _ignored = sm_cb.add_file(
        ext_real.to_string_lossy().into_owned(),
        format!("01 X.{LF}"),
    )?;
    let _ignored = sm_cb.add_file(String::new(), format!("01 Y.{LF}"))?;
    let cb_list = collect_ordered_copybooks(&sm_cb, r_id.as_u32(), &cwd_sub);
    assert_eq!(cb_list.len(), 1);

    // C header parser & CALL arity/quote/using edges.
    std::fs::write(
        real_inc.join("edge.h"),
        format!(
            "/* a * b */{LF}static inline int inl(void) {{ return 4 / 2; }}{LF}int g_var;{LF}int arr = (1;{LF}int arr2 = 2);{LF}();{LF}void max1(int a);{LF}"
        ),
    )?;
    let dummy_sp = SourceSpan::new(
        FileId::new(0),
        ByteOffset::new(0),
        ByteLength::new(1),
        ExpansionId::ROOT,
    );
    let mk = |t: &str, k: PpTokenKind| PpToken {
        kind: k,
        text: String::from(t),
        span: dummy_sp,
        spacing: SpacingHint::Space,
        zone: coblang_pp::MarginZone::AreaB,
    };
    let toks = vec![
        mk("CALL", PpTokenKind::Word),
        mk("DYNAMIC", PpTokenKind::Word),
        mk("'dyn_fn'", PpTokenKind::StringLiteral),
        mk("PRE_TOK", PpTokenKind::Word),
        mk("USING", PpTokenKind::Word),
        mk("ADDRESS", PpTokenKind::Word),
        mk("X", PpTokenKind::Word),
        mk(".", PpTokenKind::Period),
        mk("CALL", PpTokenKind::Word),
        mk("'", PpTokenKind::StringLiteral),
        mk(".", PpTokenKind::Period),
        mk("CALL", PpTokenKind::Word),
        mk(&format!("{DQ}unterm'"), PpTokenKind::StringLiteral),
        mk(".", PpTokenKind::Period),
        mk("CALL", PpTokenKind::Word),
        mk(&format!("'unterm{DQ}"), PpTokenKind::StringLiteral),
        mk(".", PpTokenKind::Period),
        mk("CALL", PpTokenKind::Word),
        mk("'max1'", PpTokenKind::StringLiteral),
        mk("USING", PpTokenKind::Word),
        mk("A", PpTokenKind::Word),
        mk("B", PpTokenKind::Word),
    ];
    let miss_abs_inc = format!("--include={}", tmp.join("no_such_abs_10b.h").display());
    let p_miss_abs =
        parse_driver_args(DriverFlavor::Cobc, &svec(&[miss_abs_inc.as_str(), "a.cob"]))?;
    assert!(!validate_c_include_headers(
        &p_miss_abs,
        &toks,
        &cwd_sub,
        "cobc",
        &mut err
    ));

    let p_many = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-static",
            "-I",
            "empty_inc",
            "-I",
            "real_inc",
            "--include=edge.h",
            "a.cob",
        ]),
    )?;
    assert!(!validate_c_include_headers(
        &p_many, &toks, &cwd_sub, "cobc", &mut err
    ));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes `cli_features.rs` `adjust_empty_eof_header` and past-EOF warning caret branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_eof_header_and_warning_caret_micro_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf7-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("p.cob"), format!("line1{LF}line2"))?;
    let mut wp = WarningPolicy::new();
    wp.apply_cli_flag("-Wextra")?;
    let mut sink = DiagnosticSink::new(wp, 10);
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("err at line 1"),
    ));
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(6),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("err at line 2"),
    ));
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::DialectExtension,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("line1 warn with line2 context"),
    ));
    let p_cbl = parse_driver_args(DriverFlavor::Coblang, &svec(&["p.cob"]))?;
    let out1 = render_diagnostics_with_caret(&p_cbl, &sm, &sink, &tmp, Some(("p.cob", 3)))?;
    assert!(out1.contains("p.cob:3:"));

    let p_caret = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-fdiagnostics-plain-output",
            "-fdiagnostics-show-caret",
            "p.cob",
        ]),
    )?;
    let out2 = render_diagnostics_with_caret(&p_caret, &sm, &sink, &tmp, Some(("p.cob", 3)))?;
    assert!(out2.contains("   line2<EOF>"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes remaining `pipeline.rs` dialect flags, `--copy`, `.words` lists, and invalid `-f` error arms.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_final_dialect_flags_and_words_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe3-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let (rc_noin, _, err_noin) = run_drv(DriverFlavor::Cobc, &[], &[], &tmp);
    assert_ne!(rc_noin, 0);
    assert!(err_noin.contains("no input files"));

    std::fs::write(tmp.join("PRE.CPY"), format!("       *> pre{LF}"))?;
    std::fs::write(tmp.join("my.words"), format!("# words{LF}"))?;
    std::fs::write(tmp.join("mybase.words"), format!("# words{LF}"))?;
    std::fs::write(
        tmp.join("p3.cob"),
        format!(
            "{LF}       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P10B3.{LF}       PROCEDURE DIVISION.{LF}           DISPLAY 'HI3'.{LF}           GOBACK.{LF}"
        ),
    )?;
    std::fs::write(
        tmp.join("bad_copy.cob"),
        format!("       COPY 'NO_SUCH.CPY'.{LF}"),
    )?;

    let (rc_fl, _, err_fl) = run_drv(
        DriverFlavor::Cobc,
        &[
            "-E",
            "--conf=ibm.conf",
            "-q",
            "-tlines=25",
            "-t=ok.lst",
            "--copy",
            "PRE.CPY",
            "-ftab-width=4",
            "-fformat=fixed",
            "-ftext-column=72",
            "-fareacheck",
            "-fno-areacheck",
            "-fttitle=hdr",
            "-fdiagnostics-color=never",
            "-ffixed-line-length=80",
            "-fcomment-paragraphs",
            "-fauthor-paragraph",
            "-fstandard-define=2",
            "-freserved-words=default",
            "-freserved-words=my.words",
            "-freserved-words=mybase",
            "p3.cob",
        ],
        &[("TMPDIR", ""), ("TMP", &tmp.to_string_lossy())],
        &tmp,
    );
    assert_eq!(rc_fl, 0, "err={err_fl}");

    for bad_args in [
        &["-fsyntax-only", "-fnot-a-real-10b-flag", "p3.cob"][..],
        &["-fsyntax-only", "-freserved-words", "p3.cob"][..],
        &["-fsyntax-only", "-fstandard-define=99", "p3.cob"][..],
        &["-fsyntax-only", "-freserved-words=no_such_wl", "p3.cob"][..],
        &["-M", "bad_copy.cob"][..],
        &["-C", "bad_copy.cob"][..],
        &["-fsyntax-only", "bad_copy.cob"][..],
        &["-c", "--include=no_such.h", "p3.cob"][..],
    ] {
        assert_ne!(run_drv(DriverFlavor::Cobc, bad_args, &[], &tmp).0, 0);
    }

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Closes remaining `-save-temps`, `.i` `#line`, and companion `.s`/`.asm`/`.c` compilation branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_final_save_temps_and_companion_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe4a-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P10B4.{LF}       PROCEDURE DIVISION.{LF}           DISPLAY 'P4'.{LF}           GOBACK.{LF}"
    );
    std::fs::write(
        tmp.join("multi.i"),
        format!("#line 1 {DQ}a.cob{DQ}{LF}{src}# 10 {DQ}b.cob{DQ}{LF}"),
    )?;

    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &["-C", "-save-temps=", "multi.i"],
            &[],
            &tmp
        )
        .0,
        0
    );
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &["-E", "-o", "out.i", "multi.i"],
            &[],
            &tmp
        )
        .0,
        0
    );
    let mut rd1 = Cursor::new(src.as_bytes());
    let mut o1 = Vec::new();
    let mut e1 = Vec::new();
    assert_eq!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(&["-C", "--save-temps", "-"]),
            &[],
            &tmp,
            &mut rd1,
            &mut o1,
            &mut e1,
        ),
        0
    );

    std::fs::write(tmp.join("s1.s"), format!(".text{LF}"))?;
    std::fs::write(tmp.join("s_ok.asm"), format!(".text{LF}"))?;
    std::fs::write(tmp.join("s2.asm"), format!("bad_asm_insn_xyz{LF}"))?;
    let abs_c = tmp.join("comp.c");
    std::fs::write(
        &abs_c,
        format!("extern int c4_ext();{LF}int c4(int a) {{ return c4_ext(a, 1); }}{LF}"),
    )?;
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &[
                "-c",
                "-I",
                ".",
                "-A",
                "-DFOO=1 -DBAR=2",
                "-o",
                "odir/",
                &abs_c.to_string_lossy()
            ],
            &[],
            &tmp,
        )
        .0,
        0
    );
    verify_c_companion_std_override_flags(&abs_c, &tmp);
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &["-c", "-o", "s1.$COB_OBJECT_EXT", "s1.s"],
            &[],
            &tmp
        )
        .0,
        0
    );
    assert_eq!(
        run_drv(DriverFlavor::Cobc, &["-c", "s_ok.asm"], &[], &tmp).0,
        0
    );
    assert!(tmp.join("s_ok.o").is_file());
    assert_ne!(
        run_drv(DriverFlavor::Cobc, &["-c", "s2.asm"], &[], &tmp).0,
        0
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies explicit `-A -std=...` / `-A --std=...` overrides and blocked assembly output error paths.
///
/// # Arguments
///
/// * `abs_c` - Absolute path to the companion `.c` test file.
/// * `tmp` - Temporary working directory for object output.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_c_companion_std_override_flags(abs_c: &Path, tmp: &Path) {
    let abs_s = abs_c.to_string_lossy();
    for (std_flag, out_name) in [
        ("-std=gnu11", "comp_std1.o"),
        ("--std=gnu11", "comp_std2.o"),
    ] {
        assert_eq!(
            run_drv(
                DriverFlavor::Cobc,
                &["-c", "-A", std_flag, "-o", out_name, &abs_s],
                &[],
                tmp,
            )
            .0,
            0
        );
    }
    assert_ne!(
        run_drv(
            DriverFlavor::Cobc,
            &["-c", "-o", "comp_std1.o/sub.o", "s1.s"],
            &[],
            tmp,
        )
        .0,
        0
    );
}

/// Closes `-m -j` module execution, `$COB_*_EXT` link suffixes, absolute `.o` inputs, and `cobcrun -c` precedence.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_final_module_job_and_linker_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe4b-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P10B4.{LF}       PROCEDURE DIVISION.{LF}           DISPLAY 'P4'.{LF}           GOBACK.{LF}"
    );
    let abs_cob = tmp.join("p4.cob");
    std::fs::write(&abs_cob, src.as_bytes())?;
    std::fs::write(tmp.join("s1.s"), format!(".text{LF}"))?;
    assert_eq!(run_drv(DriverFlavor::Cobc, &["-c", "s1.s"], &[], &tmp).0, 0);

    let (rc_mj, _, err_mj) = run_drv(
        DriverFlavor::Cobc,
        &[
            "-m",
            "-main",
            "-Q",
            "-Wl,-x",
            "-o",
            "P10B4",
            "-j=arg1 arg2",
            &abs_cob.to_string_lossy(),
        ],
        &[],
        &tmp,
    );
    assert_eq!(rc_mj, 0, "err={err_mj}");
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &["-m", "-o", "p4b.$COB_MODULE_EXT", "p4.cob"],
            &[],
            &tmp
        )
        .0,
        0
    );

    let mut rd2 = Cursor::new(src.as_bytes());
    let mut o2 = Vec::new();
    let mut e2 = Vec::new();
    assert_eq!(
        execute_compiler_driver_with_stdin(
            DriverFlavor::Cobc,
            &svec(&["-x", "-save-temps", "-o", "app4$COB_EXE_EXT", "-"]),
            &[],
            &tmp,
            &mut rd2,
            &mut o2,
            &mut e2,
        ),
        0
    );
    let abs_o = tmp.join("s1.o");
    assert_eq!(
        run_drv(
            DriverFlavor::Cobc,
            &["-x", "-o", "bdir/", "p4.cob", &abs_o.to_string_lossy()],
            &[],
            &tmp
        )
        .0,
        0
    );

    std::fs::write(tmp.join("r.cfg"), format!("physical_cancel false{LF}"))?;
    let mut co = Vec::new();
    let mut ce = Vec::new();
    let _ignored = execute_cobcrun_driver(
        &svec(&["-c", "r.cfg", "r.cfg", "NO_MOD"]),
        &[],
        &tmp,
        &mut co,
        &mut ce,
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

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
