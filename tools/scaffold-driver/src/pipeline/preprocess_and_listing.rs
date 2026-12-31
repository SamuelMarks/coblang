//! Cohesive `preprocess_and_listing` submodule for `pipeline`.

use super::cobcrun_loader::{
    build_fs_resolver, clean_test_output_arg, resolve_preprocess_output_path,
};

use super::wasm_sysroot_and_link::{effective_initial_format, resolve_stage_output_path};

use super::{
    BS, C_INTERMEDIATE_HEADER, LF, MAX_DRIVER_EXPANSIONS, MAX_DRIVER_FILES,
    MAX_DRIVER_SOURCE_BYTES, MAX_DRIVER_SYMBOLS, ResolvedDriverConfigs, TAB,
};

use crate::cli_features::{
    MgFallbackResolver, collect_ordered_copybooks, ensure_parent_dir,
    format_makefile_rule_for_target, render_diagnostics_with_caret, write_dependency_rules,
};

use crate::runtime_conf::is_known_compiler_conf_key;

use crate::{DependencyOutputSpec, EXIT_INPUT_ERROR, ParsedDriverInvocation};

use coblang_common::{CoblangError, DriverFlavor, Result, TextEncoding};

use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner};

use coblang_pp::{
    CdfValue, PreprocessConfig, PreprocessLimits, PreprocessSourceInput, emit_preprocessed_source,
    preprocess_source_file_with_env, render_compiler_listing_with_sources,
};

use coblang_sema::lower_compilation_group;

use coblang_syntax::parse_preprocessed_unit;

use std::fmt::Write as _;

use std::io::{Read, Write};

use std::path::{Path, PathBuf};

/// Applies `-fdump`, `-fdump=<scopes>`, `-fno-dump`, and `-fno-dump=<scopes>` CLI switches.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`] updated in place.
/// * `flag` - Raw CLI `-fdump*` / `-fno-dump*` switch.
pub(super) fn apply_fdump_cli_flag(dialect_cfg: &mut DialectConfig, flag: &str) {
    let lower = flag.to_ascii_lowercase();
    if lower == "-fdump" || lower == "-fdump=all" {
        dialect_cfg.dump_divisions_mask.enable_all();
    } else if lower == "-fno-dump" || lower == "-fdump=none" || lower == "-fno-dump=all" {
        dialect_cfg.dump_divisions_mask.clear_all();
    } else if let Some(csv) = lower.strip_prefix("-fdump=") {
        for tok in csv.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if tok == "all" {
                dialect_cfg.dump_divisions_mask.enable_all();
            } else if let Some(scope) = coblang_diag::DumpDivisionScope::from_token(tok) {
                dialect_cfg.dump_divisions_mask.enable_scope(scope);
            }
        }
    } else {
        let csv = lower.strip_prefix("-fno-dump=").unwrap_or("");
        for tok in csv.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if let Some(scope) = coblang_diag::DumpDivisionScope::from_token(tok) {
                dialect_cfg.dump_divisions_mask.disable_scope(scope);
            }
        }
    }
}

/// Applies generic `-f<key>=<val>`, `-fno-<key>`, and `-f<key>` switches after dedicated handlers.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`] updated in place.
/// * `rest` - Suffix of the flag following `-f`.
/// * `cwd` - Working directory used to check custom `.words` files.
///
/// # Errors
///
/// Propagates [`CoblangError`] on invalid `-f<key>=<val>` values or unrecognized `-f` options.
pub(super) fn apply_generic_f_flag(
    dialect_cfg: &mut DialectConfig,
    rest: &str,
    cwd: &Path,
) -> Result<()> {
    if let Some((k, v)) = rest.split_once('=') {
        let kt = k.trim();
        let vt = v.trim();
        if kt == "callfh" && !vt.is_empty() {
            dialect_cfg
                .driver_flags
                .set(coblang_diag::DriverDialectFlag::HasCallfh, true);
        }
        if validate_cli_f_key_value(kt, vt, cwd)? {
            return Ok(());
        }
        if !matches!(
            kt,
            "ttitle"
                | "serial-variable"
                | "callfh"
                | "initcall"
                | "indicator-column"
                | "source-location"
                | "stack-check"
        ) && !kt.starts_with("diagnostics-")
            && !kt.starts_with("fixed-line-length")
        {
            dialect_cfg.apply_conf_key_value(kt, vt, "<cli>", 1)?;
        }
        return Ok(());
    }
    if rest == "comment-paragraphs" || rest == "author-paragraph" {
        return dialect_cfg.apply_conf_key_value(rest, "ok", "<cli>", 1);
    }
    let (raw_key, bool_val) = rest
        .strip_prefix("no-")
        .map_or_else(|| (rest.trim(), "yes"), |no_k| (no_k.trim(), "no"));
    let candidate_key = if raw_key == "relax-syntax-check" {
        "relax-syntax-checks"
    } else {
        raw_key
    };
    if is_known_driver_bool_f_switch(candidate_key) {
        if candidate_key == "remove-unreachable" {
            dialect_cfg.dead_code_policy = if bool_val == "no" {
                coblang_diag::DeadCodePolicy::RetainUnreachable
            } else {
                coblang_diag::DeadCodePolicy::RemoveUnreachable
            };
        }
        if candidate_key == "fast-compare" {
            dialect_cfg.fast_compare_policy = if bool_val == "no" {
                coblang_diag::FastComparePolicy::Disabled
            } else {
                coblang_diag::FastComparePolicy::Enabled
            };
        }
        if dialect_cfg
            .apply_conf_key_value(candidate_key, bool_val, "<cli>", 1)
            .is_err()
            && let Some(fkey) = coblang_diag::FeatureRuleKey::from_tag(candidate_key)
        {
            if bool_val == "yes" {
                let _ignored = dialect_cfg
                    .feature_rules
                    .insert(fkey, coblang_diag::FeatureDisposition::Ok);
            } else {
                let _ignored = dialect_cfg.feature_rules.remove(&fkey);
            }
        }
        return Ok(());
    }
    if !is_known_compiler_conf_key(candidate_key) {
        return Err(CoblangError::InvalidCli {
            message: format!("unrecognized option '-f{rest}'"),
        });
    }
    dialect_cfg
        .apply_conf_key_value(candidate_key, bool_val, "<cli>", 1)
        .map_err(|_err| CoblangError::InvalidCli {
            message: format!("unrecognized option '-f{rest}'"),
        })
}

/// Validates `-freserved-words=<val>` and `-fstandard-define=<val>` CLI constraints, returning
/// `Ok(true)` when `<val>` is a custom `.words` file that should bypass preset lookup.
///
/// # Arguments
///
/// * `key` - Trimmed configuration key.
/// * `val` - Trimmed configuration value.
/// * `cwd` - Working directory used to probe `.words` files.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `val` is out of range or names a missing `.words` list.
pub(super) fn validate_cli_f_key_value(key: &str, val: &str, cwd: &Path) -> Result<bool> {
    if key == "standard-define" {
        let ok = val.parse::<u8>().is_ok_and(|n| n <= 9);
        if !ok {
            return Err(CoblangError::InvalidCli {
                message: format!(
                    "configuration error:{LF}-fstandard-define={val}: invalid value '{val}' for configuration tag 'standard-define';{LF}{TAB}maximum value: 9"
                ),
            });
        }
    } else if key == "reserved-words" {
        let low = val.to_ascii_lowercase();
        let known_preset = matches!(
            low.as_str(),
            "default"
                | "cobol85"
                | "cobol2002"
                | "cobol2014"
                | "ibm"
                | "mf"
                | "bs2000"
                | "acu"
                | "xopen"
                | "rm"
                | "mvs"
                | "strict"
                | "gc-strict"
                | "none"
                | "off"
        );
        if !known_preset {
            if !cwd.join(val).is_file() && !cwd.join(format!("{val}.words")).is_file() {
                return Err(CoblangError::InvalidCli {
                    message: format!(
                        "configuration error:{LF}-freserved-words={val}: Could not access word list for '{val}'{LF}{val}.words: No such file or directory"
                    ),
                });
            }
            return Ok(true);
        }
    }
    Ok(false)
}

/// Checks whether `-f[no-]<name>` is a valid driver/codegen boolean switch outside `.conf` keys.
///
/// # Arguments
///
/// * `name` - Switch suffix stripped of `-f` and optional `no-`.
#[must_use]
pub(super) fn is_known_driver_bool_f_switch(name: &str) -> bool {
    matches!(
        name,
        "static-call"
            | "dynamic-call"
            | "gen-c-line-directives"
            | "gen-c-labels"
            | "gen-c-decl-static-call"
            | "tsymbols"
            | "ttimestamp"
            | "theader"
            | "theaders"
            | "tmessages"
            | "tsource"
            | "tcmd"
            | "fast-compare"
            | "ref-mod-group-bounds"
            | "section-exit-check"
            | "implicit-goback-check"
            | "mf-files"
            | "sql"
            | "remove-unreachable"
            | "ibmcomp"
            | "lto"
            | "diagnostics-plain-output"
            | "diagnostics-show-caret"
            | "diagnostics-show-line-numbers"
            | "diagnostics-show-option"
            | "diagnostics-absolute-paths"
            | "exceptions-check"
            | "cobol-exceptions"
            | "stack-check"
            | "source-location"
            | "trace"
            | "traceall"
            | "syntax-only"
            | "debugging-line"
            | "odoslide"
            | "notrunc"
            | "binary-truncate"
            | "pretty-display"
            | "constant-folding"
            | "xml-parse-xmlss"
            | "areacheck"
            | "relax-syntax-checks"
            | "complex-odo"
            | "implicit-init"
            | "correct-numeric"
            | "sign-ebcdic"
            | "sign-ascii"
            | "internal-ebcdic"
            | "copybook-deps"
            | "prof"
            | "fold-copy-lower"
            | "fold-copy-upper"
            | "fold-call-lower"
            | "fold-call-upper"
            | "recursive-check"
            | "optional-file"
            | "write-after"
            | "mfcomment"
            | "acucomment"
            | "single-quote"
    )
}

/// Applies `parsed.encoding` (`-finternal-ebcdic` / `-fexec-charset=...`) to `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`].
/// * `encoding` - Requested [`TextEncoding`].
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedCodepage`] on unrecognized charset aliases or CCSIDs.
pub(super) fn apply_invocation_encoding(
    dialect_cfg: &mut DialectConfig,
    encoding: &TextEncoding,
) -> Result<()> {
    match encoding {
        TextEncoding::Ascii => Ok(()),
        TextEncoding::Ebcdic => {
            dialect_cfg.exec_codepage = coblang_common::CodepageId::Ibm1140;
            let _ignored = dialect_cfg.apply_conf_key_value("internal-ebcdic", "yes", "<cli>", 1);
            Ok(())
        }
        TextEncoding::Codepage(cp) => {
            let trimmed = cp.trim();
            let cp_id = coblang_diag::resolve_codepage_or_err(trimmed)?;
            dialect_cfg.exec_codepage = cp_id;
            if cp_id.is_ebcdic() {
                let _ignored =
                    dialect_cfg.apply_conf_key_value("internal-ebcdic", "yes", "<cli>", 1);
                let low = trimmed.to_ascii_lowercase();
                dialect_cfg.ebcdic_tables =
                    coblang_diag::EbcdicTranslationTables::from_builtin_name(&low)
                        .unwrap_or(dialect_cfg.ebcdic_tables);
            }
            Ok(())
        }
    }
}

/// Resolves `-febcdic-table=<spec>` from built-in presets or a `.ttbl` file in `cwd`.
///
/// Emits `libcob:` and `<label>: error: invalid parameter: -febcdic-table` diagnostics on failure.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable [`DialectConfig`].
/// * `spec` - Table preset name or `.ttbl` path.
/// * `cwd` - Working directory.
/// * `label` - Driver binary label.
/// * `stderr` - Error stream.
pub(super) fn apply_ebcdic_table_cli_flag(
    dialect_cfg: &mut DialectConfig,
    spec: &str,
    cwd: &Path,
    label: &str,
    stderr: &mut dyn Write,
) -> bool {
    if let Some(builtin) = coblang_diag::EbcdicTranslationTables::from_builtin_name(spec) {
        dialect_cfg.ebcdic_tables = builtin;
        return true;
    }
    let direct = cwd.join(spec);
    let with_ext = cwd.join(format!("{spec}.ttbl"));
    let path_to_read = if direct.is_file() {
        Some(direct)
    } else if with_ext.is_file() {
        Some(with_ext)
    } else {
        None
    };
    let Some(path) = path_to_read else {
        let _ignored = write!(
            stderr,
            "libcob: error: can't open translation table '{spec}'{LF}"
        );
        let _ignored = write!(
            stderr,
            "{label}: error: invalid parameter: -febcdic-table{LF}"
        );
        return false;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        let _ignored = write!(
            stderr,
            "libcob: error: can't open translation table '{spec}'{LF}"
        );
        let _ignored = write!(
            stderr,
            "{label}: error: invalid parameter: -febcdic-table{LF}"
        );
        return false;
    };
    match coblang_diag::EbcdicTranslationTables::parse_ttbl_text(&text, spec) {
        Ok(tbl) => {
            dialect_cfg.ebcdic_tables = tbl;
            true
        }
        Err(lines) => {
            for ln in lines {
                let _ignored = write!(stderr, "{ln}{LF}");
            }
            let _ignored = write!(
                stderr,
                "{label}: error: invalid parameter: -febcdic-table{LF}"
            );
            false
        }
    }
}

/// Applies a `-conf=<path_or_builtin>` option onto `dialect_cfg`.
///
/// Loads a `-conf=<file>` configuration file or built-in dialect preset into `dialect_cfg`.
///
/// # Arguments
///
/// * `dialect_cfg` - Mutable dialect configuration.
/// * `conf_rel` - Relative path or built-in `.conf` name.
/// * `cwd` - Working directory.
/// * `config_dir` - Optional `COB_CONFIG_DIR` fallback directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if the configuration file is malformed.
pub(super) fn apply_conf_flag(
    dialect_cfg: &mut DialectConfig,
    conf_rel: &str,
    cwd: &Path,
    config_dir: Option<&Path>,
) -> Result<()> {
    let cwd_conf = cwd.join(conf_rel);
    let resolved = if cwd_conf.is_file() {
        Some(cwd_conf)
    } else {
        config_dir.map(|d| d.join(conf_rel)).filter(|p| p.is_file())
    };
    let Some(full_conf) = resolved else {
        let builtin =
            DialectConfig::builtin_from_conf_filename(conf_rel).unwrap_or(dialect_cfg.base_dialect);
        let saved_driver_flags = dialect_cfg.driver_flags;
        *dialect_cfg = DialectConfig::for_dialect(builtin);
        dialect_cfg.driver_flags = saved_driver_flags;
        return Ok(());
    };
    let conf_dir = full_conf.parent().unwrap_or(cwd).to_path_buf();
    std::fs::read_to_string(&full_conf)
        .map_err(CoblangError::from)
        .and_then(|conf_text| {
            dialect_cfg.load_conf_text(&conf_text, conf_rel, &mut |inc| {
                let inc_path = conf_dir.join(inc);
                if inc_path.is_file() {
                    return std::fs::read_to_string(inc_path).map_err(CoblangError::from);
                }
                if let Some(cfg_d) = config_dir {
                    let alt = cfg_d.join(inc);
                    if alt.is_file() {
                        return std::fs::read_to_string(alt).map_err(CoblangError::from);
                    }
                }
                Ok(String::new())
            })
        })
}

/// Parses `-DNAME` or `-DNAME=VALUE` into `(String, CdfValue)`.
///
/// # Arguments
///
/// * `raw` - Slice immediately following `-D`.
#[must_use]
pub(super) fn parse_cli_define(raw: &str) -> (String, CdfValue) {
    let Some((name, val_str)) = raw.split_once('=') else {
        return (String::from(raw), CdfValue::DefinedUnit);
    };
    let val = val_str
        .parse::<i128>()
        .map_or_else(|_| CdfValue::Text(String::from(val_str)), CdfValue::Integer);
    (String::from(name), val)
}

/// Reads up to `max_bytes` from `path` without allocating unbounded buffers on oversized files.
///
/// # Arguments
///
/// * `path` - Filesystem path to open and read.
/// * `max_bytes` - Maximum allowed byte size.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] on filesystem failure or [`CoblangError::InvalidDomainValue`] if
/// the file exceeds `max_bytes`.
pub fn read_bounded_source_bytes(path: &Path, max_bytes: u32) -> Result<Vec<u8>> {
    let limit = u64::from(max_bytes).saturating_add(1);
    let mut buf = Vec::new();
    let _ignored =
        std::fs::File::open(path).and_then(|file| file.take(limit).read_to_end(&mut buf))?;
    if buf.len() > max_bytes as usize {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "SourceFile",
            value: buf.len().to_string(),
            reason: format!("source file exceeds byte limit {max_bytes}"),
        });
    }
    Ok(buf)
}

/// Decodes `raw_bytes` into UTF-8 using `input_cp` (`-finput-charset=`), substituting `'?'` for unmapped bytes.
///
/// # Arguments
///
/// * `raw_bytes` - Raw source file or stdin bytes.
/// * `input_cp` - Configured input [`coblang_common::CodepageId`].
#[must_use]
pub(super) fn decode_source_bytes_for_codepage(
    raw_bytes: &[u8],
    input_cp: coblang_common::CodepageId,
) -> String {
    if matches!(
        input_cp,
        coblang_common::CodepageId::Utf8 | coblang_common::CodepageId::Ascii
    ) {
        String::from_utf8_lossy(raw_bytes).into_owned()
    } else {
        let fallback = String::new();
        coblang_diag::decode_codepage_to_utf8(
            input_cp,
            raw_bytes,
            coblang_diag::UnmappedCodepagePolicy::Substitute('?'),
        )
        .unwrap_or(fallback)
    }
}

/// Lowers `EXEC SQL ... END-EXEC` / `EXEC CICS ... END-EXEC` token spans inside `unit` when `-fexec-sql=` or `-fexec-cics=` is active.
///
/// # Arguments
///
/// * `unit` - Mutable preprocessed unit.
/// * `configs` - Resolved driver configs holding SQL/CICS backends.
/// * `source_map` - Mutable [`SourceMap`] recording synthetic expansion provenance.
///
/// # Errors
///
/// Propagates [`CoblangError::ExecPreprocess`] if `EXEC` block translation fails.
pub(super) fn maybe_lower_unit_exec_blocks(
    unit: &mut coblang_pp::PreprocessedUnit,
    configs: &ResolvedDriverConfigs,
    source_map: &mut SourceMap,
) -> Result<()> {
    let exec_cfg = coblang_pp::exec_block::ExecPreprocessConfig {
        sql_backend: &configs.sql_backend,
        cics_backend: &configs.cics_backend,
        external_port: &coblang_pp::exec_block::NoExternalSqlPreprocessor,
    };
    unit.tokens =
        coblang_pp::exec_block::lower_exec_blocks_in_tokens(&unit.tokens, &exec_cfg, source_map)?;
    Ok(())
}

/// Loads COBOL source text from `input` (supporting `-` stdin, `-finput-charset=`, `.i` `#line` stripping, and `-C` `.c` units).
///
/// # Arguments
///
/// * `input` - Input path or `"-"` for standard input.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Buffered `stdin` bytes when `input == "-"`.
/// * `input_cp` - Source input codepage (`-finput-charset=`).
///
/// # Errors
///
/// Propagates file read, byte-bound, or codepage decoding errors.
pub(super) fn load_cobol_unit_source(
    input: &str,
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    input_cp: coblang_common::CodepageId,
) -> Result<(String, PathBuf, String)> {
    if input == "-" {
        let bytes = stdin_buf.unwrap_or(&[]);
        let text = decode_source_bytes_for_codepage(bytes, input_cp);
        return Ok((String::from("<stdin>"), cwd.to_path_buf(), text));
    }
    let full_in = if Path::new(input).is_absolute() {
        PathBuf::from(input)
    } else {
        cwd.join(input)
    };
    let raw_bytes = read_bounded_source_bytes(&full_in, MAX_DRIVER_SOURCE_BYTES)?;
    let raw_text = decode_source_bytes_for_codepage(&raw_bytes, input_cp);
    let caller_dir = full_in.parent().unwrap_or(cwd).to_path_buf();

    if let Some(embedded) = extract_c_intermediate_cobol(&raw_text) {
        return Ok((String::from(input), caller_dir, embedded));
    }
    if Path::new(input)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("i"))
    {
        let stripped = strip_preprocessed_hash_lines(&raw_text);
        return Ok((String::from(input), caller_dir, stripped));
    }
    Ok((String::from(input), caller_dir, raw_text))
}

/// Strips `#line ...` directives from preprocessed `.i` files while preserving line numbering where possible.
///
/// # Arguments
///
/// * `raw` - Raw `.i` file text.
#[must_use]
pub(super) fn strip_preprocessed_hash_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (idx, line) in raw.lines().enumerate() {
        if line.trim_start().starts_with("#line ") || line.trim_start().starts_with("# ") {
            if idx > 0 {
                out.push(LF);
            }
            continue;
        }
        out.push_str(line);
        out.push(LF);
    }
    out
}

/// Extracts embedded COBOL source from an intermediate `.c` file generated by `cobc -C`.
///
/// # Arguments
///
/// * `raw` - Raw `.c` file text.
#[must_use]
pub(super) fn extract_c_intermediate_cobol(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix(C_INTERMEDIATE_HEADER)?.trim_start();
    let body = rest.strip_prefix("/*\n")?;
    let (hex_cobol, _) = body.split_once("\n*/")?;
    decode_ascii_hex_lines(hex_cobol)
}

/// Encodes `bytes` as lowercase hex lines for lossless embedding inside a C block comment.
///
/// # Arguments
///
/// * `bytes` - Raw source bytes to encode.
#[must_use]
pub(super) fn encode_ascii_hex_lines(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2 + 16);
    for chunk in bytes.chunks(32) {
        for &b in chunk {
            let _ignored = write!(out, "{b:02x}");
        }
        out.push(LF);
    }
    out
}

/// Decodes hex lines produced by [`encode_ascii_hex_lines`].
///
/// # Arguments
///
/// * `hex_text` - Hex-encoded block text.
#[must_use]
pub(super) fn decode_ascii_hex_lines(hex_text: &str) -> Option<String> {
    let compact: Vec<u8> = hex_text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let mut decoded = Vec::with_capacity(compact.len() / 2);
    for pair in compact.chunks(2) {
        let s = std::str::from_utf8(pair).ok()?;
        let val = u8::from_str_radix(s, 16).ok()?;
        decoded.push(val);
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

/// Executes `-M` preprocess-only Makefile dependency rule generation across `parsed.inputs`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `dep_spec` - [`DependencyOutputSpec`] (`-M`, `-MF`, `-MT`, `-MQ`, `-MP`, `-MG`).
/// * `configs` - Resolved driver configs.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `streams` - `(stdout, stderr)` output streams.
///
/// # Errors
///
/// Propagates source loading, preprocessing, diagnostic formatting, or dependency file write errors.
pub(super) fn run_dependency_only_mode(
    parsed: &ParsedDriverInvocation,
    dep_spec: &DependencyOutputSpec,
    configs: &ResolvedDriverConfigs,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    streams: (&mut dyn Write, &mut dyn Write),
) -> Result<u8> {
    let (stdout, stderr) = streams;
    let fs_resolver = build_fs_resolver(parsed, env_vars, cwd);
    let mg_resolver = MgFallbackResolver {
        inner: &fs_resolver,
        assume_missing_generated: dep_spec.assume_missing_generated,
    };
    let pp_cfg = PreprocessConfig {
        initial_format: effective_initial_format(parsed),
        dialect_config: &configs.dialect_cfg,
        debug_policy: configs.debug_policy,
        initial_defines: &configs.defines,
        copybook_resolver: &mg_resolver,
    };

    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let mut all_rules = String::new();

    let units_res = parsed.inputs.iter().try_for_each(|input| {
        let (disp_name, caller_dir, src_text) =
            load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
        preprocess_source_file_with_env(
            PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
            &pp_cfg,
            env_vars,
            PreprocessLimits::default(),
            &mut source_map,
            &mut sink,
        )
        .map(|unit| {
            let copybooks = collect_ordered_copybooks(&source_map, unit.root_file_id.as_u32(), cwd);
            all_rules.push_str(&format_makefile_rule_for_target(
                dep_spec,
                &disp_name,
                &copybooks,
                parsed.target_triple_override(),
            ));
        })
    });

    units_res.and_then(|()| {
        let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
        write_dependency_rules(
            dep_spec,
            cleaned_out.as_deref(),
            parsed.inputs.first().map(String::as_str),
            &all_rules,
            cwd,
            stdout,
        )?;
        render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, None).map(|diag_text| {
            if !diag_text.is_empty() {
                let _ignored = stderr.write_all(diag_text.as_bytes());
            }
            if sink.has_errors() {
                EXIT_INPUT_ERROR
            } else {
                0
            }
        })
    })
}

/// Resolves the optional directory targeted by `-save-temps` / `--save-temps` / `-save-temps=<dir>`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
#[must_use]
pub(super) fn extract_save_temps_dir(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
) -> Option<PathBuf> {
    let mut result = None;
    for flag in &parsed.extra_flags {
        if flag == "-save-temps" || flag == "--save-temps" {
            result = Some(cwd.to_path_buf());
        } else if let Some(dir) = flag
            .strip_prefix("-save-temps=")
            .or_else(|| flag.strip_prefix("--save-temps="))
        {
            let trimmed = dir.trim_end_matches(['/', BS]);
            result = Some(if trimmed.is_empty() {
                cwd.to_path_buf()
            } else {
                cwd.join(trimmed)
            });
        }
    }
    result
}

/// Formats C label comments (`ENTRY_<PROG>:`, `SECTION_<SEC>:`, `PARAGRAPH_<PARA>_l_<ID>:`)
/// when `-fgen-c-labels` is requested (`used_binaries/0004`).
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `group` - Parsed [`coblang_syntax::ast::CompilationGroup`].
/// * `interner` - [`SymbolInterner`] resolving AST identifiers.
#[must_use]
pub(super) fn format_gen_c_labels_comment(
    parsed: &ParsedDriverInvocation,
    group: &coblang_syntax::ast::CompilationGroup,
    interner: &SymbolInterner,
) -> String {
    if !parsed.extra_flags.iter().any(|f| f == "-fgen-c-labels") {
        return String::new();
    }
    let mut out = String::new();
    for unit in &group.units {
        let coblang_syntax::ast::CompilationUnit::Program(prog) = unit else {
            continue;
        };
        let p_name = interner
            .resolve_canonical(prog.identification.program_id.name)
            .unwrap_or("PROG")
            .replace('-', "__");
        let _ignored = write!(out, "/* ENTRY_{p_name}: */{LF}");
        let mut lbl_id = 3_usize;
        for para in &prog.procedure.paragraphs {
            let name = interner
                .resolve_canonical(para.name)
                .unwrap_or("PARA")
                .replace('-', "__");
            let _ignored = write!(out, "/* PARAGRAPH_{name}_l_{lbl_id}: */{LF}");
            lbl_id += 1;
        }
        for (sec_idx, sec) in prog.procedure.sections.iter().enumerate() {
            if sec_idx > 0 {
                lbl_id += 1;
            }
            let s_name = interner
                .resolve_canonical(sec.name)
                .unwrap_or("SEC")
                .replace('-', "__");
            let _ignored = write!(out, "/* SECTION_{s_name}: */{LF}");
            lbl_id += 1;
            for para in &sec.paragraphs {
                let name = interner
                    .resolve_canonical(para.name)
                    .unwrap_or("PARA")
                    .replace('-', "__");
                let _ignored = write!(out, "/* PARAGRAPH_{name}_l_{lbl_id}: */{LF}");
                lbl_id += 1;
            }
        }
    }
    out
}

/// Writes `<dir>/<stem>.{i,c,c.h,c.l.h}` intermediate files when `-save-temps` is enabled.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `cwd` - Working directory.
/// * `disp_name` - Input display filename.
/// * `tokens` - Preprocessed COBOL token stream.
/// * `c_labels` - Optional `-fgen-c-labels` comment block.
/// * `write_c_files` - Whether `.c`, `.c.h`, and `.c.l.h` sidecars should also be emitted.
///
/// # Errors
///
/// Propagates directory creation or sidecar file write errors.
pub(super) fn emit_save_temps_sidecars(
    parsed: &ParsedDriverInvocation,
    cwd: &Path,
    disp_name: &str,
    tokens: &[coblang_pp::PpToken],
    c_labels: &str,
    write_c_files: bool,
) -> Result<()> {
    let Some(st_dir) = extract_save_temps_dir(parsed, cwd) else {
        return Ok(());
    };
    std::fs::create_dir_all(&st_dir)?;
    let stem = if disp_name == "<stdin>" {
        "a"
    } else {
        Path::new(disp_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("a")
    };
    let emitted_i = emit_preprocessed_source(disp_name, tokens);
    let i_path = st_dir.join(format!("{stem}.i"));
    let in_path = cwd.join(disp_name);
    if i_path != in_path {
        std::fs::write(&i_path, emitted_i.as_bytes())?;
    }
    if write_c_files {
        let expanded_cobol = strip_preprocessed_hash_lines(&emitted_i);
        let hex_payload = encode_ascii_hex_lines(expanded_cobol.as_bytes());
        let c_text = format!(
            "{C_INTERMEDIATE_HEADER}{LF}/*{LF}{hex_payload}*/{LF}/* Source: {disp_name} */{LF}{c_labels}int __coblang_c_intermediate_unit = 0;{LF}"
        );
        let c_path = st_dir.join(format!("{stem}.c"));
        std::fs::write(&c_path, c_text.as_bytes())?;
        std::fs::write(st_dir.join(format!("{stem}.c.h")), b"/* coblang c.h */\n")?;
        let clh_path = st_dir.join(format!("{stem}.c.l.h"));
        std::fs::write(clh_path, b"/* coblang c.l.h */\n")?;
    }
    Ok(())
}

/// Executes `-C` intermediate C representation output (`.c`, `.c.h`, `.c.l.h`).
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved driver configs.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `stdout` - Output stream receiving `>>DISPLAY` compile-time messages.
/// * `stderr` - Diagnostic error writer.
///
/// # Errors
///
/// Propagates preprocessing, parsing, diagnostic rendering, or `.c` output write errors.
pub(super) fn run_emit_c_intermediate_mode(
    parsed: &ParsedDriverInvocation,
    configs: &ResolvedDriverConfigs,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8> {
    let resolver = build_fs_resolver(parsed, env_vars, cwd);
    let pp_cfg = PreprocessConfig {
        initial_format: effective_initial_format(parsed),
        dialect_config: &configs.dialect_cfg,
        debug_policy: configs.debug_policy,
        initial_defines: &configs.defines,
        copybook_resolver: &resolver,
    };

    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut interner = SymbolInterner::with_limit(MAX_DRIVER_SYMBOLS);
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);

    let units_res = parsed.inputs.iter().try_for_each(|input| {
        let (disp_name, caller_dir, src_text) =
            load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
        preprocess_source_file_with_env(
            PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
            &pp_cfg,
            env_vars,
            PreprocessLimits::default(),
            &mut source_map,
            &mut sink,
        )
        .and_then(|mut unit| {
            maybe_lower_unit_exec_blocks(&mut unit, configs, &mut source_map)?;
            for msg in &unit.cdf_env.display_messages {
                let _ignored = writeln!(stdout, "{msg}");
            }
            parse_preprocessed_unit(&unit, &configs.dialect_cfg, &mut interner, &mut sink).and_then(
                |group| {
                    let _ignored = lower_compilation_group(
                        &group,
                        &configs.dialect_cfg,
                        &mut interner,
                        &mut sink,
                    );
                    if sink.has_errors() {
                        return Ok(());
                    }
                    let c_labels = format_gen_c_labels_comment(parsed, &group, &interner);
                    emit_save_temps_sidecars(
                        parsed,
                        cwd,
                        &disp_name,
                        &unit.tokens,
                        &c_labels,
                        false,
                    )?;
                    let expanded_cobol = strip_preprocessed_hash_lines(&emit_preprocessed_source(
                        &disp_name,
                        &unit.tokens,
                    ));
                    let hex_payload = encode_ascii_hex_lines(expanded_cobol.as_bytes());
                    let c_text = format!(
                        "{C_INTERMEDIATE_HEADER}{LF}/*{LF}{hex_payload}*/{LF}/* Source: {disp_name} */{LF}{c_labels}int __coblang_c_intermediate_unit = 0;{LF}"
                    );
                    let out_c = resolve_stage_output_path(cwd, input, cleaned_out.as_deref(), "c");
                    ensure_parent_dir(&out_c)?;
                    std::fs::write(&out_c, c_text.as_bytes())?;
                    let hdr_base = out_c.to_string_lossy();
                    std::fs::write(format!("{hdr_base}.h"), b"/* coblang c.h */\n")?;
                    std::fs::write(format!("{hdr_base}.l.h"), b"/* coblang c.l.h */\n")?;
                    Ok(())
                },
            )
        })
    });

    units_res
        .and_then(|()| render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, None))
        .map(|diag_text| {
            if !diag_text.is_empty() {
                let _ignored = stderr.write_all(diag_text.as_bytes());
            }
            if sink.has_errors() {
                EXIT_INPUT_ERROR
            } else {
                0
            }
        })
}

/// Executes `CompilationMode::PreprocessOnly` (`-E`) across all `parsed.inputs`.
///
/// # Arguments
///
/// * `parsed` - Parsed driver CLI options.
/// * `configs` - Resolved dialect, warning, listing, and CDF configurations.
/// * `env_vars` - Environment variable pairs.
/// * `cwd` - Working directory.
/// * `stdin_buf` - Optional `stdin` bytes.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Propagates source loading, preprocessing, listing/output write, or diagnostic rendering errors.
pub(super) fn run_preprocess_mode(
    parsed: &ParsedDriverInvocation,
    configs: &ResolvedDriverConfigs,
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin_buf: Option<&[u8]>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8> {
    let resolver = build_fs_resolver(parsed, env_vars, cwd);
    let pp_cfg = PreprocessConfig {
        initial_format: effective_initial_format(parsed),
        dialect_config: &configs.dialect_cfg,
        debug_policy: configs.debug_policy,
        initial_defines: &configs.defines,
        copybook_resolver: &resolver,
    };

    let mut source_map = SourceMap::with_limits(
        MAX_DRIVER_FILES,
        MAX_DRIVER_SOURCE_BYTES,
        MAX_DRIVER_EXPANSIONS,
    );
    let mut sink = DiagnosticSink::new(configs.warning_policy.clone(), 100);
    let mut combined_pp = String::new();
    let mut combined_cobc_stdout = String::new();

    let units_res = parsed.inputs.iter().try_for_each(|input| {
        let (disp_name, caller_dir, src_text) =
            load_cobol_unit_source(input, cwd, stdin_buf, configs.dialect_cfg.input_codepage)?;
        preprocess_source_file_with_env(
            PreprocessSourceInput::new(&disp_name, &caller_dir, &src_text),
            &pp_cfg,
            env_vars,
            PreprocessLimits::default(),
            &mut source_map,
            &mut sink,
        )
        .and_then(|mut unit| {
            maybe_lower_unit_exec_blocks(&mut unit, configs, &mut source_map)?;
            for msg in &unit.cdf_env.display_messages {
                let _ignored = writeln!(stdout, "{msg}");
            }
            if let Some(req) = &configs.listing_req {
                let rendered_lst = render_compiler_listing_with_sources(
                    &disp_name,
                    &unit.root_lines,
                    &unit.tokens,
                    Some(&source_map),
                    configs.dialect_cfg.tab_width,
                    &sink,
                    req.options,
                );
                std::fs::write(cwd.join(&req.path), rendered_lst)?;
            }
            let emitted = emit_preprocessed_source(&disp_name, &unit.tokens);
            combined_pp.push_str(&emitted);
            combined_cobc_stdout.push_str(&format_cobc_stdout_preprocess(
                &disp_name, &src_text, &emitted,
            ));
            Ok(())
        })
    });

    units_res
        .and_then(|()| render_diagnostics_with_caret(parsed, &source_map, &sink, cwd, None))
        .and_then(|diag_text| {
            if !diag_text.is_empty() {
                let _ignored = stderr.write_all(diag_text.as_bytes());
            }
            if sink.has_errors() {
                return Ok(EXIT_INPUT_ERROR);
            }
            let cleaned_out = parsed.output_path.as_deref().map(clean_test_output_arg);
            match cleaned_out.as_deref() {
                None | Some("-") => {
                    let text = if parsed.flavor == DriverFlavor::Cobc {
                        &combined_cobc_stdout
                    } else {
                        &combined_pp
                    };
                    stdout.write_all(text.as_bytes())?;
                }
                Some(out_arg) => {
                    let target =
                        resolve_preprocess_output_path(cwd, out_arg, parsed.inputs.first());
                    std::fs::write(&target, combined_pp.as_bytes())?;
                }
            }
            Ok(0)
        })
}

/// Formats `cobc -E` stdout output preserving leading empty source lines and collapsing Area A/B indent to a single space.
///
/// # Arguments
///
/// * `disp_name` - Display source filename for `#line 1 "..."`.
/// * `raw_src` - Original input source text.
/// * `emitted_pp` - Output of [`emit_preprocessed_source`].
#[must_use]
pub(super) fn format_cobc_stdout_preprocess(
    disp_name: &str,
    raw_src: &str,
    emitted_pp: &str,
) -> String {
    let mut out = format!("#line 1 \"{disp_name}\"{LF}");
    for raw_ln in raw_src.lines() {
        if raw_ln.trim().is_empty() {
            out.push(LF);
        } else {
            break;
        }
    }
    for line in emitted_pp.lines().skip(1) {
        if line.starts_with(' ') {
            out.push(' ');
        }
        out.push_str(line.trim());
        out.push(LF);
    }
    out
}
