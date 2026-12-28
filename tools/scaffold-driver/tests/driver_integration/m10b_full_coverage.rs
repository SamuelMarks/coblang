//! Integration tests for `m10b_full_coverage` (m10b full coverage).

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, CobolExitCode, CompilationMode, Dialect, DriverFlavor, ExpansionId,
    FileId, Result, SourceFormat, SourceSpan,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticNote, DiagnosticSink, SourceMap, WarningGroup,
    WarningPolicy,
};
use coblang_pp::{CopybookResolver, FilesystemCopybookResolver, PpToken, PpTokenKind, SpacingHint};
use coblang_scaffold_driver::cli_features::{
    MgFallbackResolver, collect_ordered_copybooks, ensure_parent_dir, format_makefile_rule,
    render_diagnostics_with_caret, render_driver_query, strip_call_convention_modifiers,
    strip_return_path_wrapper, validate_c_include_headers, write_dependency_rules,
};
use coblang_scaffold_driver::runtime_conf::{
    evaluate_runtime_config, expand_runtime_env_template, is_known_compiler_conf_key,
    parse_runtime_bool, prevalidate_compiler_conf, write_runtime_conf_report,
};
use coblang_scaffold_driver::{
    DependencyEmissionMode, DependencyOutputSpec, DependencyTarget, DriverQuery, LinkBindingMode,
    execute_cobcrun_driver, execute_compiler_driver, execute_compiler_driver_with_stdin,
    parse_cobcrun_args, parse_driver_args,
};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Tab character (`0x09`).
const TAB: char = '\u{0009}';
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

/// Runs `execute_compiler_driver` with `flavor` and returns `(exit_code, stdout, stderr)`.
///
/// # Arguments
///
/// * `flavor` - Driver personality.
/// * `args` - CLI arguments excluding `argv[0]`.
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

/// Covers CLI option parsing, stage extension inference, link binding transitions, bundled `-j*`,
/// and attached short options in `lib.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn parse_driver_and_cobcrun_all_flag_branches() -> Result<()> {
    let c_stage_locked =
        parse_driver_args(DriverFlavor::Cobc, &svec(&["-C", "-o", "x.o", "a.cob"]))?;
    assert!(c_stage_locked.emit_c_intermediate.is_enabled());
    assert_eq!(c_stage_locked.mode, CompilationMode::CompileModule);

    let mod_stage_locked =
        parse_driver_args(DriverFlavor::Cobc, &svec(&["-m", "-o", "x.o", "a.cob"]))?;
    assert_eq!(mod_stage_locked.mode, CompilationMode::CompileModule);

    let p_obj_macro = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-o", "out.$COB_OBJECT_EXT", "a.cob"]),
    )?;
    assert_eq!(p_obj_macro.mode, CompilationMode::CompileObject);

    let p_asm = parse_driver_args(DriverFlavor::Cobc, &svec(&["-o", "out.asm", "a.cob"]))?;
    assert_eq!(p_asm.mode, CompilationMode::EmitAssembly);

    let p_obj = parse_driver_args(DriverFlavor::Cobc, &svec(&["-o", "out.obj", "a.cob"]))?;
    assert_eq!(p_obj.mode, CompilationMode::CompileObject);

    let p_nostat_dyn =
        parse_driver_args(DriverFlavor::Cobc, &svec(&["-fno-static-call", "a.cob"]))?;
    assert_eq!(p_nostat_dyn.link_binding, LinkBindingMode::DefaultDynamic);

    let p_nostat_sel = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-K", "SUB1", "-fno-static-call", "a.cob"]),
    )?;
    assert_eq!(p_nostat_sel.link_binding, LinkBindingMode::SelectiveStatic);

    let p_stat_k = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-static", "-K", "SUB1", "-KSUB2", "a.cob"]),
    )?;
    assert_eq!(p_stat_k.link_binding, LinkBindingMode::ForceStaticAll);

    let p_k_att = parse_driver_args(DriverFlavor::Cobc, &svec(&["-KSUB1", "a.cob"]))?;
    assert_eq!(p_k_att.link_binding, LinkBindingMode::SelectiveStatic);

    let p_misc = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "--copy",
            "B1.CPY",
            "-copy=B2.CPY",
            "-conf",
            "default.conf",
            "--conf=ibm.conf",
            "--save-temps=st",
            "-tlines=40",
            "-t=out.lst",
            "-MFdeps.d",
            "-MTt1.o",
            "-MQt2.o",
            "-A-DFOO=1",
            "-Q-Wl,-v",
            "-jdgxmbcvqwF",
            "a.cob",
        ]),
    )?;
    assert_eq!(p_misc.format, SourceFormat::Free);
    assert!(p_misc.job_run.is_some());

    let p_j_eq_empty = parse_driver_args(DriverFlavor::Cobc, &svec(&["--job=", "a.cob"]))?;
    assert_eq!(p_j_eq_empty.job_run.and_then(|j| j.raw_args), None);
    let p_j_eq_val = parse_driver_args(DriverFlavor::Cobc, &svec(&["-j=arg1", "a.cob"]))?;
    assert_eq!(
        p_j_eq_val.job_run.and_then(|j| j.raw_args).as_deref(),
        Some("arg1")
    );
    let p_j_tail = parse_driver_args(DriverFlavor::Cobc, &svec(&["-jhello", "a.cob"]))?;
    assert_eq!(
        p_j_tail.job_run.and_then(|j| j.raw_args).as_deref(),
        Some("hello")
    );

    let cr_ver = parse_cobcrun_args(&svec(&["-V"]), Some(":dir1::dir2:"))?;
    assert_eq!(cr_ver.query, Some(DriverQuery::Version));
    assert_eq!(cr_ver.module_dirs.len(), 2);
    let cr_hlp = parse_cobcrun_args(&svec(&["-h"]), None)?;
    assert_eq!(cr_hlp.query, Some(DriverQuery::Help));
    let cr_mod = parse_cobcrun_args(&svec(&["MYMOD", "argA", "--flagB"]), None)?;
    assert_eq!(cr_mod.module_name, "MYMOD");
    assert_eq!(cr_mod.program_args, svec(&["argA", "--flagB"]));

    Ok(())
}

/// Covers compiler `.conf` pre-validation branches in `runtime_conf.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_conf_compiler_conf_prevalidation_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-rc1-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let cfg_dir = tmp.join("cfgdir");
    std::fs::create_dir_all(&cfg_dir)?;

    let mut err = Vec::new();
    assert!(!prevalidate_compiler_conf("", &tmp, None, true, &mut err));
    assert!(!prevalidate_compiler_conf(
        "missing.conf",
        &tmp,
        None,
        true,
        &mut err
    ));

    std::fs::write(tmp.join("a.conf"), format!("include {DQ}b.conf{DQ}{LF}"))?;
    std::fs::write(tmp.join("b.conf"), format!("include 'a.conf'{LF}"))?;
    err.clear();
    assert!(!prevalidate_compiler_conf(
        "a.conf", &tmp, None, true, &mut err
    ));
    assert!(String::from_utf8_lossy(&err).contains("recursive inclusion"));

    std::fs::write(tmp.join("noval.conf"), format!("# comment{LF}include{LF}"))?;
    assert!(!prevalidate_compiler_conf(
        "noval.conf",
        &tmp,
        None,
        false,
        &mut err
    ));
    std::fs::write(tmp.join("noval2.conf"), format!("includeif{LF}"))?;
    assert!(!prevalidate_compiler_conf(
        "noval2.conf",
        &tmp,
        None,
        false,
        &mut err
    ));

    std::fs::write(
        cfg_dir.join("partial.conf"),
        format!("includeif {DQ}nonexistent_opt.conf{DQ}{LF}name = {DQ}custom{DQ}{LF}bare_word{LF}"),
    )?;
    assert!(prevalidate_compiler_conf(
        "partial.conf",
        &tmp,
        Some(&cfg_dir),
        false,
        &mut err
    ));
    err.clear();
    assert!(!prevalidate_compiler_conf(
        "partial.conf",
        &tmp,
        Some(&cfg_dir),
        true,
        &mut err
    ));
    assert!(String::from_utf8_lossy(&err).contains("no definition of"));

    std::fs::write(
        tmp.join("with_preset.conf"),
        format!("include {DQ}default.conf{DQ}{LF}tab-width: 8{LF}"),
    )?;
    assert!(prevalidate_compiler_conf(
        "with_preset.conf",
        &tmp,
        None,
        true,
        &mut err
    ));

    assert!(is_known_compiler_conf_key("tab-width"));
    assert!(is_known_compiler_conf_key("odoslide"));
    assert!(is_known_compiler_conf_key("acu-literals"));
    assert!(!is_known_compiler_conf_key("totally-unknown-10b-key"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `cobcrun` `.cfg` loading, typed tag validation, template expansion, and `--runtime-conf` reporting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_conf_cfg_evaluation_and_template_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-rc2-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mut env_map = BTreeMap::new();
    env_map.insert(String::from("SET_V"), String::from("hello"));
    env_map.insert(String::from("EMPTY_V"), String::new());
    assert_eq!(
        expand_runtime_env_template(
            concat!(
                "a=${SET_V} b=${EMPTY_V",
                ":-fb1} c=${UNSET",
                ":fb2} d=${UNSET} e=${UNCLOSED"
            ),
            &env_map
        ),
        "a=hello b=fb1 c=fb2 d= e=${UNCLOSED"
    );
    assert_eq!(parse_runtime_bool("yes"), Some(true));
    assert_eq!(parse_runtime_bool("off"), Some(false));
    assert_eq!(parse_runtime_bool("bogus"), None);

    let mut err = Vec::new();
    assert!(evaluate_runtime_config(Some("nope.cfg"), &[], &tmp, &mut err).is_none());
    let empty_ok = evaluate_runtime_config(
        Some("runtime_empty.cfg"),
        &[
            (String::from("COB_CONFIG_DIR"), String::from("not_a_dir")),
            (String::from("COB_LIBRARY_PATH"), String::from("d1::d2")),
            (String::from("COB_PRE_LOAD"), String::from("m1::m2")),
            (String::from("COB_PHYSICAL_CANCEL"), String::from("1")),
        ],
        &tmp,
        &mut err,
    );
    assert!(empty_ok.is_some());
    assert!(String::from_utf8_lossy(&err).contains("not a directory"));
    if let Some(cfg) = &empty_ok {
        let mut rep = Vec::new();
        write_runtime_conf_report(cfg, &mut rep);
        assert!(String::from_utf8_lossy(&rep).contains("yes"));
    }

    std::fs::write(
        tmp.join("sub.cfg"),
        format!("physical_cancel false{LF}exit_msg bye{LF}"),
    )?;
    std::fs::write(
        tmp.join("good.cfg"),
        format!(
            "# header{LF}include {DQ}sub.cfg{DQ}{LF}includeif {DQ}opt_missing.cfg{DQ}{LF}setenv MY_K={DQ}val{DQ}{LF}unsetenv MY_K{LF}pre_load pA:pB{LF}library_path libA:libB{LF}load_case lower{LF}varseq_format gc{LF}sort_chunk 256K{LF}sort_memory 16M{LF}sort_memory 1G{LF}sort_memory 200000{LF}trace_file /tmp/trc.log{LF}alias FOO=BAR{LF}"
        ),
    )?;
    let good = evaluate_runtime_config(
        None,
        &[(String::from("COB_RUNTIME_CONFIG"), String::from("good.cfg"))],
        &tmp,
        &mut err,
    );
    assert!(good.is_some());
    if let Some(mut cfg) = good {
        cfg.physical_cancel = (false, String::from("default"));
        let mut rep = Vec::new();
        write_runtime_conf_report(&cfg, &mut rep);
        assert!(String::from_utf8_lossy(&rep).contains("(default)"));
    }

    std::fs::write(tmp.join("cyc1.cfg"), format!("include cyc2.cfg{LF}"))?;
    std::fs::write(tmp.join("cyc2.cfg"), format!("include cyc1.cfg{LF}"))?;
    assert!(evaluate_runtime_config(Some("cyc1.cfg"), &[], &tmp, &mut err).is_none());

    std::fs::write(tmp.join("bad_inc.cfg"), format!("include{LF}"))?;
    assert!(evaluate_runtime_config(Some("bad_inc.cfg"), &[], &tmp, &mut err).is_none());

    std::fs::write(
        tmp.join("bad_tags.cfg"),
        format!(
            "setenv{LF}unsetenv{LF}unknown_tag 1{LF}physical_cancel{LF}physical_cancel maybe{LF}load_case bad{LF}varseq_format bad{LF}sort_chunk 4K{LF}sort_memory 999G{LF}trace_file a:b;c{LF}"
        ),
    )?;
    assert!(evaluate_runtime_config(Some("bad_tags.cfg"), &[], &tmp, &mut err).is_none());

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `cli_features.rs` queries and `ensure_parent_dir`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_queries_and_parent_dir_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf1a-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    ensure_parent_dir(Path::new(""))?;
    ensure_parent_dir(Path::new("plain.d"))?;
    ensure_parent_dir(&tmp.join("sub_a/sub_b/out.d"))?;
    assert!(tmp.join("sub_a/sub_b").is_dir());
    assert_eq!(
        strip_return_path_wrapper(&format!("$(_return_path {DQ}foo/bar{DQ})")),
        "foo/bar"
    );

    for q in [
        DriverQuery::Version,
        DriverQuery::DumpVersion,
        DriverQuery::Help,
        DriverQuery::Info,
        DriverQuery::ListReserved,
        DriverQuery::ListRegisters,
        DriverQuery::ListIntrinsics,
        DriverQuery::ListMnemonics,
        DriverQuery::ListSystem,
        DriverQuery::ListExceptions,
        DriverQuery::GenerateEbcdicTable(String::from("IBM037,ISO8859-1")),
        DriverQuery::GenerateEbcdicTable(String::from("IBM500,ASCII")),
    ] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            render_driver_query("gcobol", Dialect::Cobol2014, &q, &mut out, &mut err),
            CobolExitCode::SUCCESS
        );
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        render_driver_query(
            "cobc",
            Dialect::Gnu,
            &DriverQuery::GenerateEbcdicTable(String::from("bad_spec")),
            &mut out,
            &mut err
        ),
        CobolExitCode::ERROR
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers `-MG` copybook fallback and Makefile dependency rule formatting/writing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_dependencies_and_mg_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf1b-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    std::fs::write(tmp.join("REAL.CPY"), format!("       01 X PIC 9.{LF}"))?;
    let fs_res = FilesystemCopybookResolver {
        include_dirs: vec![tmp.clone()],
        extra_extensions: Vec::new(),
        cob_copy_dir: None,
        library_dirs: BTreeMap::new(),
    };
    let mg_off = MgFallbackResolver {
        inner: &fs_res,
        assume_missing_generated: false,
    };
    assert!(mg_off.resolve_copybook("REAL.CPY", None, &tmp).is_ok());
    assert!(mg_off.resolve_copybook("MISSING", None, &tmp).is_err());

    let mg_on = MgFallbackResolver {
        inner: &fs_res,
        assume_missing_generated: true,
    };
    let (p1, _) = mg_on.resolve_copybook("GEN.CPY", None, &tmp)?;
    assert_eq!(p1, Path::new("GEN.CPY"));
    let lib_quoted = format!("{DQ}MYLIB{DQ}");
    let (p2, _) = mg_on.resolve_copybook("GEN2", Some(&lib_quoted), &tmp)?;
    assert_eq!(p2, Path::new("MYLIB/GEN2.CPY"));

    let mut sm = SourceMap::new();
    let root_id = sm.add_file(String::from("prog.cob"), format!("ID DIVISION.{LF}"))?;
    let _ignored = sm.add_file(
        String::from("/outside_10b_virtual/EXT.CPY"),
        format!("01 A.{LF}"),
    )?;
    let _ignored = sm.add_file(
        String::from("/outside_10b_virtual/EXT.CPY"),
        format!("01 A.{LF}"),
    )?;
    let books = collect_ordered_copybooks(&sm, root_id.as_u32(), &tmp);
    assert_eq!(books.len(), 1);

    let spec_q = DependencyOutputSpec {
        mode: DependencyEmissionMode::SideEffectMd,
        output_file: None,
        targets: vec![
            DependencyTarget::Literal(String::from("t1.o")),
            DependencyTarget::Quoted(String::from("a b#c$d.o")),
        ],
        emit_phony_targets: true,
        assume_missing_generated: false,
    };
    let long_books = vec![
        String::from("very_long_copybook_path_alpha_0001.cpy"),
        String::from("very_long_copybook_path_beta_0002.cpy"),
    ];
    let rule = format_makefile_rule(&spec_q, "/", &long_books);
    assert!(rule.contains(r"a\ b\#c$$d.o"));
    assert!(rule.contains("very_long_copybook_path_beta_0002.cpy:"));

    let mut sink_out = Vec::new();
    write_dependency_rules(
        &spec_q,
        Some("custom/out.bin"),
        Some("prog.cob"),
        &rule,
        &tmp,
        &mut sink_out,
    )?;
    assert!(tmp.join("custom/out.d").is_file());
    write_dependency_rules(&spec_q, None, Some("/"), &rule, &tmp, &mut sink_out)?;
    assert!(tmp.join("a.d").is_file());

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Builds a dummy [`PpToken`] for unit tests.
///
/// # Arguments
///
/// * `text` - Token text.
/// * `kind` - Token classification.
fn mk_test_tok(text: &str, kind: PpTokenKind) -> PpToken {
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

/// Covers C include header validation, prototype extraction, comment stripping, and `CALL` arity rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_c_header_and_call_modifier_branches() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf2-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let inc_dir = tmp.join("inc");
    std::fs::create_dir_all(&inc_dir)?;

    let mut toks: Vec<PpToken> = [
        ("CALL", PpTokenKind::Word),
        ("STATIC", PpTokenKind::Word),
        ("'c_two'", PpTokenKind::StringLiteral),
        ("USING", PpTokenKind::Word),
        ("BY", PpTokenKind::Word),
        ("VALUE", PpTokenKind::Word),
        ("SIZE", PpTokenKind::Word),
        ("IS", PpTokenKind::Word),
        ("4", PpTokenKind::Word),
        ("A", PpTokenKind::Word),
        ("OF", PpTokenKind::Word),
        ("REC", PpTokenKind::Word),
        ("(", PpTokenKind::Word),
        ("1", PpTokenKind::Word),
        (")", PpTokenKind::Word),
        ("ADDRESS", PpTokenKind::Word),
        ("OF", PpTokenKind::Word),
        ("B", PpTokenKind::Word),
        ("RETURNING", PpTokenKind::Word),
        ("R", PpTokenKind::Word),
        (".", PpTokenKind::Period),
        ("CALL", PpTokenKind::Word),
        ("DYNAMIC", PpTokenKind::Word),
        ("'dyn_fn'", PpTokenKind::StringLiteral),
        (".", PpTokenKind::Period),
    ]
    .into_iter()
    .map(|(t, k)| mk_test_tok(t, k))
    .collect();
    assert_eq!(
        strip_call_convention_modifiers(&mut toks),
        vec![String::from("c_two")]
    );

    std::fs::write(tmp.join("unbal_brace.h"), format!("int x; }}{LF}"))?;
    std::fs::write(tmp.join("unbal_paren.h"), format!("int f());{LF}"))?;
    let mut stderr = Vec::new();
    let p_brace = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["--include=unbal_brace.h", "a.cob"]),
    )?;
    assert!(!validate_c_include_headers(
        &p_brace,
        &toks,
        &tmp,
        "cobc",
        &mut stderr
    ));
    let p_paren = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["--include=unbal_paren.h", "a.cob"]),
    )?;
    assert!(!validate_c_include_headers(
        &p_paren,
        &toks,
        &tmp,
        "cobc",
        &mut stderr
    ));

    let abs_hdr = inc_dir.join("api.h");
    std::fs::write(
        &abs_hdr,
        format!(
            "/* block */{LF}// line{LF}#define X {DQ}/* not comment */{DQ}{LF}typedef int my_t;{LF}void z0(void);{LF}void z1();{LF}int var_fn(const char *fmt, ...);{LF}int c_two(int a, void *b);{LF}"
        ),
    )?;
    let p_ok = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&["-static", "-I", "inc/", "--include=api.h", "a.cob"]),
    )?;
    assert!(validate_c_include_headers(
        &p_ok,
        &toks,
        &tmp,
        "cobc",
        &mut stderr
    ));
    let p_abs = parse_driver_args(
        DriverFlavor::Cobc,
        &[
            String::from("--include"),
            abs_hdr.to_string_lossy().into_owned(),
            String::from("a.cob"),
        ],
    )?;
    assert!(validate_c_include_headers(
        &p_abs,
        &toks,
        &tmp,
        "cobc",
        &mut stderr
    ));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies diagnostic notes, `COPY IN` formatting, and `-fno-diagnostics-*` overrides.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_diagnostic_notes_and_flag_overrides() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf3a-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mut sm0 = SourceMap::new();
    let fid0 = sm0.add_file(
        String::from("p.cob"),
        format!("       COPY 'MISS.CPY' IN MYLIB.{LF}"),
    )?;
    let mut sink0 = DiagnosticSink::new(WarningPolicy::new(), 10);
    let sp0 = SourceSpan::new(
        fid0,
        ByteOffset::new(7),
        ByteLength::new(15),
        ExpansionId::ROOT,
    );
    let mut d_copy = Diagnostic::error(
        DiagnosticCode::E0001Preprocessor,
        Some(sp0),
        String::from("cannot find copybook `MISS.CPY`: No such file or directory"),
    );
    d_copy.notes.push(DiagnosticNote {
        span: Some(sp0),
        message: String::from("included here"),
    });
    sink0.emit(d_copy);
    sink0.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        None,
        String::from("unknown or invalid COBOL verb `BOGUS`"),
    ));
    let p_coblang = parse_driver_args(DriverFlavor::Coblang, &svec(&["p.cob"]))?;
    let plain_cb = render_diagnostics_with_caret(&p_coblang, &sm0, &sink0, &tmp, None)?;
    assert!(plain_cb.contains("p.cob:1:8: error: cannot find copybook"));

    let p_coblang_abs = parse_driver_args(
        DriverFlavor::Coblang,
        &svec(&["-fdiagnostics-absolute-paths", "p.cob"]),
    )?;
    let abs_cb = render_diagnostics_with_caret(&p_coblang_abs, &sm0, &sink0, &tmp, None)?;
    assert!(abs_cb.contains(":1:8: error:"));

    let p_cobc_flags = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-fdiagnostics-show-caret",
            "-fno-diagnostics-show-caret",
            "-fdiagnostics-show-caret",
            "-fno-diagnostics-show-line-numbers",
            "-fdiagnostics-absolute-paths",
            "-fno-diagnostics-absolute-paths",
            "p.cob",
        ]),
    )?;
    let cobc_fmt = render_diagnostics_with_caret(&p_cobc_flags, &sm0, &sink0, &tmp, None)?;
    assert!(cobc_fmt.contains("MYLIB/MISS.CPY: No such file or directory"));
    assert!(cobc_fmt.contains("syntax error, unexpected Identifier"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies exact `GnuCOBOL` `0029` caret truncation and no-trailing-newline `<EOF>` behavior.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cli_features_caret_exact_0029_nonleof_and_longyl() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-cf3b-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let mut sm_nonl = SourceMap::new();
    let f_nonl = sm_nonl.add_file(
        String::from("nonleof.cob"),
        format!("DISPLAY 'HELLO'.{TAB}   "),
    )?;
    let mut wp_all = WarningPolicy::new();
    wp_all.apply_cli_flag("-Wextra")?;
    let mut sink_nonl = DiagnosticSink::new(wp_all, 10);
    sink_nonl.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::DialectExtension,
        Some(SourceSpan::new(
            f_nonl,
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )),
        String::from("line not terminated by a newline"),
    ));
    let p_plain_caret = parse_driver_args(
        DriverFlavor::Cobc,
        &svec(&[
            "-fdiagnostics-plain-output",
            "-fdiagnostics-show-caret",
            "nonleof.cob",
        ]),
    )?;
    let out_nonl = render_diagnostics_with_caret(&p_plain_caret, &sm_nonl, &sink_nonl, &tmp, None)?;
    assert!(out_nonl.contains(&format!(" > DISPLAY 'HELLO'.<EOF>{LF}")));

    let mut sm_long = SourceMap::new();
    let _ignored = sm_long.add_file(String::from("longyl.cob"), "d".repeat(79))?;
    let mut sink_long = DiagnosticSink::new(WarningPolicy::new(), 10);
    sink_long.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        None,
        String::from("empty compilation unit"),
    ));
    let out_long = render_diagnostics_with_caret(
        &p_plain_caret,
        &sm_long,
        &sink_long,
        &tmp,
        Some(("longyl.cob", 2)),
    )?;
    assert_eq!(
        out_long,
        format!("longyl.cob:2: error: PROGRAM-ID header missing{LF}")
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Covers remaining `pipeline.rs` execution paths: `-C` intermediate C round-trip, `-save-temps`,
/// `--tlines`, `-febcdic-table`, `-Wbogus`, `-cb_conf` error, and `cobcrun` positional dir/cfg modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn pipeline_intermediate_c_save_temps_and_cobcrun_modes() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-10b-pipe-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. P10B.{LF}       PROCEDURE DIVISION.{LF}       MAIN-SEC SECTION.{LF}       P-ONE.{LF}           DISPLAY 'OK10B'.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("p10b.cob"), src.as_bytes())?;

    let (code_c, _, diag_c) = run_drv(
        DriverFlavor::Cobc,
        &["-C", "-fgen-c-labels", "--save-temps=st", "p10b.cob"],
        &[],
        &tmp,
    );
    assert_eq!(code_c, 0, "err={diag_c}");
    assert!(tmp.join("p10b.c").is_file());
    let (code_obj, _, diag_obj) = run_drv(DriverFlavor::Cobc, &["-c", "p10b.c"], &[], &tmp);
    assert_eq!(code_obj, 0, "err={diag_obj}");
    assert!(
        tmp.join(if cfg!(windows) { "p10b.obj" } else { "p10b.o" })
            .is_file()
    );

    let (code_lst, _, diag_lst) = run_drv(
        DriverFlavor::Cobc,
        &[
            "-E",
            "-T=wide.lst",
            "-tlines=10",
            "-ftsymbols",
            "-fno-theader",
            "-fno-tmessages",
            "-o",
            "p10b.i",
            "p10b.cob",
        ],
        &[],
        &tmp,
    );
    assert_eq!(code_lst, 0);
    assert!(diag_lst.contains("using 20"));
    let (code_i, _, _) = run_drv(DriverFlavor::Cobc, &["-fsyntax-only", "p10b.i"], &[], &tmp);
    assert_eq!(code_i, 0);

    let mut stdin_reader = Cursor::new(src.as_bytes());
    let mut out_s = Vec::new();
    let mut err_s = Vec::new();
    let code_stdin = execute_compiler_driver_with_stdin(
        DriverFlavor::Cobc,
        &svec(&["-fsyntax-only", "-free", "-save-temps", "-"]),
        &[],
        &tmp,
        &mut stdin_reader,
        &mut out_s,
        &mut err_s,
    );
    assert_eq!(code_stdin, 0);

    let (bad_warn_rc, _, bad_warn_msg) = run_drv(
        DriverFlavor::Cobc,
        &["-Wnot-a-real-warning", "p10b.cob"],
        &[],
        &tmp,
    );
    assert_ne!(bad_warn_rc, 0);
    assert!(bad_warn_msg.contains("unrecognized option"));

    let (bad_conf_rc, _, bad_conf_msg) = run_drv(
        DriverFlavor::Cobc,
        &["-cb_conf=no_such_key:1", "p10b.cob"],
        &[],
        &tmp,
    );
    assert_ne!(bad_conf_rc, 0);
    assert!(bad_conf_msg.contains("configuration error:"));

    let (bad_ttbl_rc, _, bad_ttbl_msg) = run_drv(
        DriverFlavor::Cobc,
        &["-fsyntax-only", "-febcdic-table=missing_tbl", "p10b.cob"],
        &[],
        &tmp,
    );
    assert_ne!(bad_ttbl_rc, 0);
    assert!(bad_ttbl_msg.contains("-febcdic-table"));

    std::fs::write(tmp.join("my.cfg"), format!("physical_cancel true{LF}"))?;
    std::fs::create_dir_all(tmp.join("mdir"))?;
    let mut cr_out = Vec::new();
    let mut cr_err = Vec::new();
    let rc_report = execute_cobcrun_driver(
        &svec(&["my.cfg", "-r"]),
        &[],
        &tmp,
        &mut cr_out,
        &mut cr_err,
    );
    assert_eq!(rc_report, 0);
    let rc_missing_mod = execute_cobcrun_driver(
        &svec(&["mdir/", "NOSUCHMOD"]),
        &[],
        &tmp,
        &mut cr_out,
        &mut cr_err,
    );
    assert_ne!(rc_missing_mod, 0);

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies OS-specific `PATHSEP` (`':'` on Unix, `';'` on Windows) validation on `trace_file` in `evaluate_runtime_config_for_os`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_conf_os_pathsep_trace_file_coverage() -> Result<()> {
    use coblang_common::TargetOsFamily;
    use coblang_scaffold_driver::runtime_conf::evaluate_runtime_config_for_os;

    let tmp = std::env::temp_dir().join(format!("coblang-10b-rtsep-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let mut err = Vec::new();

    std::fs::write(
        tmp.join("unix_bad_trace.cfg"),
        format!("trace_file /tmp:/temp{LF}"),
    )?;
    assert!(
        evaluate_runtime_config_for_os(
            Some("unix_bad_trace.cfg"),
            &[],
            &tmp,
            TargetOsFamily::Linux,
            &mut err,
        )
        .is_none()
    );
    assert!(String::from_utf8_lossy(&err).contains("should not contain ':'"));

    std::fs::write(
        tmp.join("win_bad_trace.cfg"),
        format!("trace_file C:\\tmp;C:\\temp{LF}"),
    )?;
    err.clear();
    assert!(
        evaluate_runtime_config_for_os(
            Some("win_bad_trace.cfg"),
            &[],
            &tmp,
            TargetOsFamily::Windows,
            &mut err,
        )
        .is_none()
    );
    assert!(String::from_utf8_lossy(&err).contains("should not contain ';'"));

    std::fs::write(
        tmp.join("win_ok_trace.cfg"),
        format!("trace_file C:\\tmp\\trace.log{LF}"),
    )?;
    assert!(
        evaluate_runtime_config_for_os(
            Some("win_ok_trace.cfg"),
            &[],
            &tmp,
            TargetOsFamily::Windows,
            &mut err,
        )
        .is_some()
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Verifies that WebAssembly cross-target sandboxes (`wasm_target.txt`) enforce POSIX `':'`
/// `trace_file` diagnostics and `.o` Makefile dependency rules even when hosted on Windows.
///
/// # Errors
///
/// Returns `CoblangError` if temporary fixture creation or cleanup fails.
///
/// # Panics
///
/// Panics if any cross-target runtime configuration or Makefile rule assertion fails.
#[test]
fn wasm_sandbox_runtime_conf_and_makefile_ext_coverage() -> Result<()> {
    use coblang_common::TargetOsFamily;
    use coblang_scaffold_driver::cli_features::format_makefile_rule_for_target;
    use coblang_scaffold_driver::runtime_conf::{
        effective_runtime_config_os_family, evaluate_runtime_config,
    };

    let tmp = std::env::temp_dir().join(format!("coblang-10b-wasm-rtsep-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    std::fs::write(
        tmp.join("unix_bad_trace.cfg"),
        format!("trace_file /tmp:/temp{LF}"),
    )?;

    let empty_cfg_env = vec![
        (String::from("COB_CONFIG_DIR"), String::new()),
        (String::from("LC_ALL"), String::from("C")),
    ];
    assert_eq!(
        effective_runtime_config_os_family(&empty_cfg_env, &tmp, TargetOsFamily::Windows),
        TargetOsFamily::Windows
    );
    let custom_cfg_dir = tmp.join("custom_cfg");
    std::fs::create_dir_all(&custom_cfg_dir)?;
    let cfg_env = vec![
        (String::from("COB_CONFIG_DIR"), String::from("custom_cfg")),
        (String::from("LC_ALL"), String::from("C")),
    ];
    assert_eq!(
        effective_runtime_config_os_family(&cfg_env, &tmp, TargetOsFamily::Windows),
        TargetOsFamily::Windows
    );
    std::fs::write(custom_cfg_dir.join("wasm_target.txt"), "wasm32-wasip1\n")?;
    assert_eq!(
        effective_runtime_config_os_family(&cfg_env, &tmp, TargetOsFamily::Windows),
        TargetOsFamily::Linux
    );
    std::fs::create_dir_all(tmp.join("_coblang_cfg"))?;
    std::fs::write(
        tmp.join("_coblang_cfg").join("wasm_target.txt"),
        "wasm32-wasip1\n",
    )?;
    assert_eq!(
        effective_runtime_config_os_family(&[], &tmp, TargetOsFamily::Windows),
        TargetOsFamily::Linux
    );
    let mut err = Vec::new();
    assert!(evaluate_runtime_config(Some("unix_bad_trace.cfg"), &[], &tmp, &mut err).is_none());
    assert!(String::from_utf8_lossy(&err).contains("should not contain ':'"));

    let default_dep_spec = DependencyOutputSpec {
        mode: DependencyEmissionMode::PreprocessOnlyM,
        output_file: None,
        targets: Vec::new(),
        emit_phony_targets: false,
        assume_missing_generated: false,
    };
    let root_rule = format_makefile_rule_for_target(&default_dep_spec, "/", &[], None);
    assert!(root_rule.starts_with("a."));
    let wasm_rule =
        format_makefile_rule_for_target(&default_dep_spec, "prog.cob", &[], Some("wasm32-wasip1"));
    assert!(wasm_rule.starts_with("prog.o:"));
    let win_rule = format_makefile_rule_for_target(
        &default_dep_spec,
        "prog.cob",
        &[],
        Some("x86_64-pc-windows-msvc"),
    );
    assert!(win_rule.starts_with("prog.obj:"));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
