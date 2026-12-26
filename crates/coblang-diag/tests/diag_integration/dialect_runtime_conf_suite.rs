//! Integration tests for `dialect_runtime_conf_suite` (dialect runtime conf suite).

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, CodepageId, Dialect, ExpansionId, LineNumber, Result,
    SourceSpan,
};
use coblang_diag::dialect_conf::SourceFormatVariant;
use coblang_diag::{
    AreaCheckMode, DialectConfig, DriverDialectFlag, PhysicalCancelMode, RuntimeBoolFlag,
    RuntimeBoolFlags, RuntimeConfig, RuntimeLoadCase, SourceMap, UnmappedCodepagePolicy,
    transcode_codepage_bytes,
};

/// Exercises `.conf` completeness, `include`/`includeif`, `SourceFormatVariant`, `tab-width`, and `defaultbyte`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dialect_conf_completeness_formats_and_defaultbyte() -> Result<()> {
    assert_eq!(
        DialectConfig::builtin_from_conf_filename("config/rm.conf"),
        Some(Dialect::MicroFocus)
    );
    assert_eq!(
        DialectConfig::builtin_from_conf_filename("unknown.conf"),
        None
    );

    let mut noop_inc = |_: &str| Ok(String::new());
    let mut incomplete = DialectConfig::for_dialect(Dialect::Gnu);
    assert!(
        incomplete
            .load_conf_text(r#"name: "Empty Conf""#, "empty.conf", &mut noop_inc)
            .is_err()
    );
    assert!(
        incomplete
            .load_conf_text("include", "bare.conf", &mut noop_inc)
            .is_err()
    );
    assert!(
        incomplete
            .load_conf_text("includeif", "bare2.conf", &mut noop_inc)
            .is_err()
    );
    assert!(
        incomplete
            .load_conf_text(r#"include """#, "empty_inc.conf", &mut noop_inc)
            .is_err()
    );
    assert!(
        incomplete
            .load_conf_text("malformed_entry", "bad.conf", &mut noop_inc)
            .is_err()
    );
    assert!(
        incomplete
            .load_conf_text(r#"include "self.conf""#, "self.conf", &mut |p| {
                Ok(format!(r#"include "{p}""#))
            })
            .is_err()
    );

    let tab = char::from(9);
    assert!(
        incomplete
            .load_conf_text(
                r#"include "missing_req.conf""#,
                "req_fail.conf",
                &mut |inc| Err(CoblangError::ConfigLoad {
                    path: std::path::PathBuf::from(inc),
                    line: LineNumber::ONE,
                    message: String::from("missing"),
                }),
            )
            .is_err()
    );
    let doc = format!(
        "\ninclude{tab}\"default.conf\"\ninclude \"custom_empty.conf\"\nincludeif{tab}\"missing_opt.conf\"\ninclude if-exists \"missing_opt2.conf\"\ninclude \"nonempty.conf\"\nname: 'O#wn' # comment\n"
    );
    let mut via_builtin = DialectConfig::for_dialect(Dialect::Cobol85);
    assert!(
        via_builtin
            .load_conf_text(&doc, "own.conf", &mut |inc| match inc {
                "default.conf" | "custom_empty.conf" => noop_inc(inc),
                "nonempty.conf" => Ok(String::from("tab-width: 8")),
                other => Err(CoblangError::ConfigLoad {
                    path: std::path::PathBuf::from(other),
                    line: LineNumber::ONE,
                    message: String::from("missing"),
                }),
            })
            .is_ok()
    );
    assert_eq!(via_builtin.base_dialect, Dialect::Default);
    assert_eq!(via_builtin.profile_name, "O#wn");
    core::hint::black_box(Ok(()))
}

/// Exercises `SourceFormatVariant` key parsing across `MicroFocus` and standard profiles.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dialect_conf_source_format_variants() -> Result<()> {
    let mut mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    assert!(
        mf_cfg
            .apply_conf_key_value("format", "free", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(mf_cfg.format_variant, SourceFormatVariant::XOpen);

    let mut via_builtin = DialectConfig::for_dialect(Dialect::Default);
    for (fmt, expected_var) in [
        ("fixed", SourceFormatVariant::Fixed),
        ("cobol85", SourceFormatVariant::Cobol85),
        ("variable", SourceFormatVariant::Variable),
        ("xcard", SourceFormatVariant::XCard),
        ("crt", SourceFormatVariant::Crt),
        ("free", SourceFormatVariant::IsoFree),
        ("xopen", SourceFormatVariant::XOpen),
        ("mf", SourceFormatVariant::XOpen),
        ("cobolx", SourceFormatVariant::CobolX),
        ("terminal", SourceFormatVariant::Terminal),
        ("auto", SourceFormatVariant::Auto),
    ] {
        assert!(
            via_builtin
                .apply_conf_key_value("format", fmt, "<cli>", 1)
                .is_ok()
        );
        assert_eq!(via_builtin.format_variant, expected_var);
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `relax-syntax-checks`, `tab-width` multi-stops, and character-literal `defaultbyte`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dialect_conf_relax_tabs_and_defaultbyte() -> Result<()> {
    let mut gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    assert!(gnu_cfg.is_intrinsic_enabled("ABS"));
    assert!(
        gnu_cfg
            .apply_conf_key_value("relax-syntax-checks", "no", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(gnu_cfg.area_check, AreaCheckMode::Warn);
    assert!(
        gnu_cfg
            .apply_conf_key_value("relax-syntax-checks", "no", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(gnu_cfg.area_check, AreaCheckMode::Error);
    assert!(
        gnu_cfg
            .apply_conf_key_value("relax-syntax-checks", "yes", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(gnu_cfg.area_check, AreaCheckMode::Warn);
    assert!(
        gnu_cfg
            .apply_conf_key_value("areacheck", "no", "<cli>", 1)
            .is_ok()
    );
    assert!(
        gnu_cfg
            .apply_conf_key_value("relax-syntax-checks", "yes", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(gnu_cfg.area_check, AreaCheckMode::Disabled);

    assert!(
        gnu_cfg
            .apply_conf_key_value("tab-width", "6,1,4", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(gnu_cfg.tab_width, 6);
    assert_eq!(gnu_cfg.tab_stops, vec![6, 1, 4]);
    for bad_tw in ["6,1,a", "0", "65"] {
        assert!(
            gnu_cfg
                .apply_conf_key_value("tab-width", bad_tw, "<cli>", 1)
                .is_err()
        );
    }

    for (raw, expected) in [
        ("A", Some(b'A')),
        (r#""5""#, Some(b'5')),
        ("'Z'", Some(b'Z')),
        ("5", Some(5)),
        ("0x41", Some(0x41)),
        ("init", None),
        ("none", None),
        ("space", Some(b' ')),
        ("zero", Some(0)),
        ("high-value", Some(0xFF)),
        ("quote", Some(b'"')),
    ] {
        assert!(
            gnu_cfg
                .apply_conf_key_value("defaultbyte", raw, "<cli>", 1)
                .is_ok()
        );
        assert_eq!(gnu_cfg.default_byte, expected);
    }
    for bad_db in [r#""""#, "0xZZ", "too_long"] {
        assert!(
            gnu_cfg
                .apply_conf_key_value("defaultbyte", bad_db, "<cli>", 1)
                .is_err()
        );
    }
    assert!(
        gnu_cfg
            .apply_conf_key_value("comment-paragraphsok", "yes", "<cli>", 1)
            .is_err()
    );
    assert!(
        gnu_cfg
            .apply_conf_key_value("author-paragraph", "invalid_disp", "<cli>", 1)
            .is_err()
    );
    let mut ibm_cfg = DialectConfig::for_dialect(Dialect::Ibm);
    assert!(
        ibm_cfg
            .apply_conf_key_value("relax-syntax-checks", "no", "<cli>", 1)
            .is_ok()
    );
    assert_eq!(ibm_cfg.area_check, AreaCheckMode::Error);
    core::hint::black_box(Ok(()))
}

/// Exercises extended `.conf` policy keys (`text-column`, `cobol-exceptions`, ACU intrinsics, registers, etc.).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dialect_conf_extended_keys_and_acu_intrinsics() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Acu);
    assert!(cfg.is_intrinsic_enabled("ABS"));
    assert!(!cfg.is_intrinsic_enabled("SUBSTITUTE"));
    cfg.apply_not_intrinsic_cli_flag("ABS, ");
    assert!(!cfg.is_intrinsic_enabled("ABS"));
    cfg.apply_not_reserved_words_spec("ALTER, ");

    for (k, v) in [
        ("areacheck", "yes"),
        ("areacheck", "error"),
        ("text-column", "80"),
        ("not-register", "LIN, ,COL=ALIAS"),
        ("register", "LIN, ,COL=ALIAS"),
        ("not-reserved", "ALTER, "),
        ("subscript-check", "full"),
        ("subscript-check", "max"),
        ("subscript-check", "yes"),
        ("subscript-check", "no"),
        ("ref-mod-zero-length", "yes"),
        ("ref-mod-zero-length", "no"),
        ("fold-copy", "lower"),
        ("fold-copy", "upper"),
        ("fold-copy", "none"),
        ("partial-replace-when-literal-src", "skip"),
        ("partial-replace-when-literal-src", "ok"),
        ("partial-replace-when-literal-src", "error"),
        ("partial-replace-when-literal-src", "unconformable"),
        ("partial-replace-when-literal-src", "warning"),
        ("reserved-words", "default"),
        ("standard-define", "8"),
        ("cobol-exceptions", "no"),
        ("cobol-exceptions", "EC-SIZE"),
        ("exec-charset", "utf-8"),
        ("exec-national-charset", "cp1140"),
        ("intrinsic-function", r#""""#),
        ("intrinsic-function", r#""ABS""#),
    ] {
        assert!(cfg.apply_conf_key_value(k, v, "<cli>", 1).is_ok());
    }

    for (k, bad_v) in [
        ("format", "bogus"),
        ("areacheck", "bogus"),
        ("text-column", "8"),
        ("text-column", "abc"),
        ("subscript-check", "bogus"),
        ("ref-mod-zero-length", "bogus"),
        ("fold-copy", "bogus"),
        ("partial-replace-when-literal-src", "bogus"),
        ("reserved-words", "bogus"),
        ("standard-define", "abc"),
        ("standard-define", "99"),
        ("exec-charset", "bogus_charset"),
    ] {
        assert!(cfg.apply_conf_key_value(k, bad_v, "<cli>", 1).is_err());
    }
    core::hint::black_box(Ok(()))
}

/// Exercises valid runtime `.cfg` parsing, `include`/`includeif`, `setenv`/`unsetenv`, and `${VAR:-default}` expansion.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_cfg_valid_loading_and_env_expansion() -> Result<()> {
    let env_fn = |name: &str| {
        if name == "ENV_TRACE" {
            Some(String::from("/var/log"))
        } else {
            None
        }
    };
    let mut loader = |inc: &str| match inc {
        "nested/child.cfg" => Ok(String::from("bell on")),
        other => Err(CoblangError::ConfigLoad {
            path: std::path::PathBuf::from(other),
            line: LineNumber::ONE,
            message: String::from("not found"),
        }),
    };

    let mut clean_rt = RuntimeConfig::default();
    let valid_doc = concat!(
        "\n# runtime config\n",
        "setenv SUBDIR=nested\n",
        "setenv EMPTYVAR=\n",
        "setenv REMOVED=gone\n",
        "unsetenv REMOVED\n",
        "include \"${SUBDIR:-fallback}/child.cfg\"\n",
        "includeif \"${MISSING_OPT:opt_missing.cfg}\"\n",
        "includeif \"${EMPTYVAR:-opt2.cfg}\"\n",
        "COB_PHYSICAL_CANCEL = no\n",
        "COB_PHYSICAL_CANCEL = yes\n",
        "load_case: 1\n",
        "load_case 2\n",
        "load_case 0\n",
        "varseq_format = 3\n",
        "pre_load mod_a:mod_b\n",
        "library_path /tmp/a:/tmp/b\n",
        "core_on_error false\n",
        "redirect_display true\n",
        "ls_nulls true\n",
        "ls_split false\n",
        "ls_validate true\n",
        "ls_fixed false\n",
        "sync true\n",
        "unix_lf true\n",
        "display_warn false\n",
        "legacy false\n",
        "sort_chunk 256K\n",
        "sort_memory 16M\n",
        "dump_width 2G\n",
        "dump_width 120\n",
        "file_path /tmp/files\n",
        "trace_file ${ENV_TRACE}/run.log\n",
        "trace_format ${REMOVED:-fmt_default}\n",
        "core_filename core.out\n",
        "dump_file ${UNSET_PLAIN}${\"${UNCLOSED\n",
        "display_print_pipe lpr\n",
        "display_print_file prn.out\n",
        "display_punch_file pch.out\n",
    );
    assert!(
        clean_rt
            .load_cfg_text(valid_doc, "root.cfg", &env_fn, &mut loader)
            .is_ok()
    );
    assert_eq!(clean_rt.physical_cancel, PhysicalCancelMode::PhysicalUnload);
    assert_eq!(clean_rt.load_case, RuntimeLoadCase::Preserve);
    assert_eq!(clean_rt.varseq_format, 3);
    assert_eq!(clean_rt.pre_load, vec!["mod_a", "mod_b"]);
    assert_eq!(clean_rt.library_path, vec!["/tmp/a", "/tmp/b"]);
    assert_eq!(
        clean_rt.bool_flags.get(RuntimeBoolFlag::CoreOnError),
        Some(false)
    );
    assert_eq!(clean_rt.bool_flags.get(RuntimeBoolFlag::Bell), Some(true));
    assert_eq!(RuntimeBoolFlags::default().get(RuntimeBoolFlag::Bell), None);
    assert_eq!(clean_rt.dump_width, Some(120));
    assert_eq!(clean_rt.trace_file.as_deref(), Some("/var/log/run.log"));
    assert_eq!(clean_rt.trace_format.as_deref(), Some("fmt_default"));
    assert_eq!(clean_rt.display_punch_file.as_deref(), Some("pch.out"));
    core::hint::black_box(Ok(()))
}

/// Exercises all error branches in `RuntimeConfig::load_cfg_text` and `apply_cfg_key_value`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_cfg_error_branches() -> Result<()> {
    let tab = char::from(9);
    let tab_self = format!(r#"include{tab}"self.cfg""#);
    let tab_if_self = format!(r#"includeif{tab}"self.cfg""#);
    for bad_doc in [
        "include",
        r#"include """#,
        r#"include "missing_req.cfg""#,
        tab_self.as_str(),
        tab_if_self.as_str(),
        "unknown_tag 1",
        "setenv",
        "setenv ==bar",
        "unsetenv",
        "physical_cancel maybe",
        "load_case 9",
        "varseq_format 9",
        "varseq_format abc",
        "pre_load",
        "library_path",
        "core_on_error invalid",
        "sort_chunk 0",
        "sort_chunk xyz",
        "trace_file",
    ] {
        let mut err_rt = RuntimeConfig::default();
        assert!(
            err_rt
                .load_cfg_text(bad_doc, "self.cfg", &|_| None, &mut |inc| {
                    if inc == "self.cfg" {
                        Ok(String::new())
                    } else {
                        Err(CoblangError::ConfigLoad {
                            path: std::path::PathBuf::from(inc),
                            line: LineNumber::ONE,
                            message: String::from("missing"),
                        })
                    }
                })
                .is_err()
        );
    }
    core::hint::black_box(Ok(()))
}

/// Closes remaining driver-flavor, codepage transcode error, and source-map out-of-bounds span regions.
///
/// # Errors
///
/// Returns `CoblangError` if `SourceMap::add_file` fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobc_gcobol_flavor_codepage_and_source_map_region_closure() -> Result<()> {
    let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
    assert!(!gnu.is_cobc_flavor());
    assert!(!gnu.is_strict_standard_cobol());
    gnu.driver_flags.set(DriverDialectFlag::CobcFlavor, true);
    assert!(gnu.is_cobc_flavor());
    gnu.enable_gcobol_flavor();
    assert!(gnu.is_gcobol_flavor());

    let mut cob23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    assert!(cob23.is_strict_standard_cobol());
    cob23.enable_gcobol_flavor();
    assert!(!cob23.is_strict_standard_cobol());

    assert!(
        transcode_codepage_bytes(
            &[0xFF],
            CodepageId::Utf8,
            CodepageId::Ascii,
            UnmappedCodepagePolicy::StrictError,
        )
        .is_err()
    );

    let mut sm = SourceMap::default();
    let fid = sm.add_file(String::from("short.cob"), String::from("ABCD"))?;
    let oob_span = SourceSpan::new(
        fid,
        ByteOffset::new(99),
        ByteLength::ZERO,
        ExpansionId::ROOT,
    );
    assert!(sm.resolve_span(oob_span).is_err());
    Ok(())
}
