//! `cobcrun` runtime `.cfg` and `cobc` `.conf` configuration validation and `--runtime-conf` reporter.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cli_features::strip_return_path_wrapper;

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';
/// Tab character (`0x09`).
const TAB: char = '\u{0009}';
/// Backslash character (`0x5C`).
const BS: char = '\u{005c}';
/// Single-quote character (`0x27`).
const SQ: char = '\u{0027}';

/// Ordered compiler configuration keys required when a `.conf` file does not include a standard preset.
pub const REQUIRED_COMPILER_CONF_KEYS: &[&str] = &[
    "reserved-words",
    "tab-width",
    "text-column",
    "pic-length",
    "word-length",
    "literal-length",
    "numeric-literal-length",
    "align-record",
    "keycompress",
    "align-opt",
    "defaultbyte",
    "standard-define",
    "format",
    "binary-size",
    "binary-byteorder",
    "assign-clause",
    "screen-section-rules",
    "dpc-in-data",
    "subscript-check",
    "filename-mapping",
    "pretty-display",
    "binary-truncate",
    "complex-odo",
    "odoslide",
    "init-justify",
    "indirect-redefines",
    "relax-syntax-checks",
    "ref-mod-zero-length",
    "relax-level-hierarchy",
    "local-implies-recursive",
    "sticky-linkage",
    "move-ibm",
    "perform-osvs",
    "arithmetic-osvs",
    "constant-folding",
    "hostsign",
    "program-name-redefinition",
    "accept-update",
    "accept-auto",
    "console-is-crt",
    "no-echo-means-secure",
    "line-col-zero-default",
    "report-column-plus",
    "display-special-fig-consts",
    "binary-comp-1",
    "numeric-pointer",
    "move-non-numeric-lit-to-numeric-is-zero",
    "implicit-assign-dynamic-var",
    "device-mnemonics",
    "xml-parse-xmlss",
    "areacheck",
    "comment-paragraphs",
    "control-division",
    "partial-replace-when-literal-src",
    "memory-size-clause",
    "multiple-file-tape-clause",
    "label-records-clause",
    "value-of-clause",
    "data-records-clause",
    "top-level-occurs-clause",
    "same-as-clause",
    "type-to-clause",
    "usage-type",
    "synchronized-clause",
    "sync-left-right",
    "special-names-clause",
    "goto-statement-without-name",
    "stop-literal-statement",
    "stop-identifier-statement",
    "stop-error-statement",
    "debugging-mode",
    "use-for-debugging",
    "padding-character-clause",
    "next-sentence-phrase",
    "listing-statements",
    "title-statement",
    "entry-statement",
    "move-noninteger-to-alphanumeric",
    "occurs-max-length-without-subscript",
    "length-in-data-division",
    "move-figurative-constant-to-numeric",
    "move-figurative-space-to-numeric",
    "move-figurative-quote-to-numeric",
    "odo-without-to",
    "odo-last-varlen",
    "section-segments",
    "alter-statement",
    "call-overflow",
    "numeric-boolean",
    "hexadecimal-boolean",
    "national-literals",
    "hexadecimal-national-literals",
    "national-character-literals",
    "hp-octal-literals",
    "acu-literals",
    "ebcdic-symbolic-characters",
    "word-continuation",
    "not-exception-before-exception",
    "accept-display-extensions",
    "renames-uncommon-levels",
    "larger-redefines",
    "symbolic-constant",
    "constant-78",
    "constant-01",
    "perform-varying-without-by",
    "reference-out-of-declaratives",
    "reference-bounds-check",
    "program-prototypes",
    "call-convention-mnemonic",
    "call-convention-linkage",
    "numeric-value-for-edited-item",
    "incorrect-conf-sec-order",
    "define-constant-directive",
    "free-redefines-position",
    "records-mismatch-record-clause",
    "record-delimiter",
    "sequential-delimiters",
    "record-delim-with-fixed-recs",
    "record-sequential-advancing",
    "missing-statement",
    "missing-period",
    "zero-length-literals",
    "xml-generate-extra-phrases",
    "continue-after",
    "goto-entry",
    "depending-on-not-fixed",
    "binary-sync-clause",
    "nonnumeric-with-numeric-group-usage",
    "assign-variable",
    "assign-using-variable",
    "assign-ext-dyn",
    "assign-disk-from",
    "vsam-status",
    "self-call-recursive",
    "record-contains-depending-clause",
    "picture-l",
];

/// Pre-validates `-conf=<file>` recursive `include` / `includeif` chains and (when `require_complete_preset` is set) dialect completeness.
///
/// Returns `true` when valid, or writes `GnuCOBOL`-compatible diagnostics to `stderr` and returns `false`.
///
/// # Arguments
///
/// * `raw_conf_arg` - Raw path supplied to `-conf=<path>`.
/// * `cwd` - Working directory.
/// * `config_dir` - Optional `COB_CONFIG_DIR` override directory.
/// * `require_complete_preset` - Enforce full `default.conf` tag completeness (`cobc` parity).
/// * `stderr` - Diagnostic error stream.
pub fn prevalidate_compiler_conf(
    raw_conf_arg: &str,
    cwd: &Path,
    config_dir: Option<&Path>,
    require_complete_preset: bool,
    stderr: &mut dyn Write,
) -> bool {
    let clean_rel = strip_return_path_wrapper(raw_conf_arg);
    if clean_rel.is_empty() {
        emit_conf_missing("", &[], stderr);
        return false;
    }
    let mut ctx = CompilerConfScanCtx {
        cwd,
        config_dir,
        stack: Vec::new(),
        active_set: BTreeSet::new(),
        defined_keys: BTreeSet::new(),
        saw_preset: false,
    };

    if !scan_compiler_conf_tree(&clean_rel, false, &mut ctx, stderr) {
        return false;
    }

    if require_complete_preset && !ctx.saw_preset {
        let missing: Vec<&&str> = REQUIRED_COMPILER_CONF_KEYS
            .iter()
            .filter(|&&k| !ctx.defined_keys.contains(k))
            .collect();
        if !missing.is_empty() {
            let _ignored = write!(
                stderr,
                "configuration error:{LF}{clean_rel}: missing definitions:{LF}"
            );
            for k in missing {
                let _ignored = write!(stderr, "{TAB}no definition of '{k}'{LF}");
            }
            return false;
        }
    }
    true
}

/// Additional recognized `.conf` configuration tags beyond [`REQUIRED_COMPILER_CONF_KEYS`].
const EXTRA_KNOWN_COMPILER_CONF_KEYS: &[&str] = &[
    "accept-display-extensions",
    "acu-literals",
    "acucobol-literals",
    "allocate-statement",
    "alter-statement",
    "assign-disk-from",
    "assign-ext-dyn",
    "assign-using-variable",
    "assign-variable",
    "author-paragraph",
    "binary-sync-clause",
    "call-overflow",
    "call-statement",
    "constant-01",
    "constant-78",
    "continue-after",
    "copy-statement",
    "debugging-mode",
    "default-colseq",
    "default-file-colseq",
    "define-constant-directive",
    "depending-on-not-fixed",
    "display-sign",
    "ebcdic-symbolic-characters",
    "ebcdic-table",
    "ec-exception",
    "eject-statement",
    "entry-statement",
    "exec-cics",
    "exec-national-charset",
    "exec-sql",
    "float-decimal-usage",
    "fold-copy",
    "ref-mod-group-bounds",
    "free-format",
    "free-redefines-position",
    "function-id",
    "goto-entry",
    "hexadecimal-boolean",
    "hexadecimal-national-literals",
    "hp-octal-literals",
    "incorrect-conf-sec-order",
    "indexed-by-clause",
    "indexed-organization",
    "inline-perform",
    "input-charset",
    "intrinsic-function",
    "json-statement",
    "larger-redefines",
    "larger-redefines-ok",
    "length-in-data-division",
    "listing-statements",
    "memory-size-clause",
    "missing-period",
    "missing-statement",
    "move-figurative-constant-to-numeric",
    "move-figurative-quote-to-numeric",
    "move-figurative-space-to-numeric",
    "move-noninteger-to-alphanumeric",
    "national-character-literals",
    "national-literals",
    "national-usage",
    "next-sentence-phrase",
    "nonnumeric-with-numeric-group-usage",
    "not-exception-before-exception",
    "numeric-boolean",
    "numeric-value-for-edited-item",
    "occurs-max-length-without-subscript",
    "odo-last-varlen",
    "odo-without-to",
    "oo-cobol",
    "padding-character-clause",
    "perform-varying-without-by",
    "picture-l",
    "program-prototypes",
    "record-contains-depending-clause",
    "record-delim-with-fixed-recs",
    "record-delimiter",
    "record-sequential-advancing",
    "records-mismatch-record-clause",
    "redefines-with-value",
    "reference-bounds-check",
    "reference-modification",
    "reference-out-of-declaratives",
    "relax-syntax",
    "renames-clause",
    "renames-uncommon-levels",
    "replace-statement",
    "report-writer",
    "scope-terminators",
    "section-segments",
    "self-call-recursive",
    "sequential-delimiters",
    "sort-merge",
    "source-format",
    "stop-error-statement",
    "string-unstring",
    "symbolic-constant",
    "title-statement",
    "transaction-statement",
    "typedef-clause",
    "use-for-debugging",
    "utf8-usage",
    "validate-statement",
    "vsam-status",
    "word-continuation",
    "xml-generate-extra-phrases",
    "xml-statement",
    "zero-length-literals",
];

/// Checks whether `key` is a recognized compiler `.conf` configuration tag for `-f<key>` CLI validation.
///
/// # Arguments
///
/// * `key` - Lowercase compiler configuration key stripped of `-f` / `-fno-`.
#[must_use]
pub fn is_known_compiler_conf_key(key: &str) -> bool {
    REQUIRED_COMPILER_CONF_KEYS.contains(&key) || EXTRA_KNOWN_COMPILER_CONF_KEYS.contains(&key)
}

/// Mutable state threaded through recursive `.conf` prevalidation.
struct CompilerConfScanCtx<'a> {
    /// Working directory.
    cwd: &'a Path,
    /// Optional `COB_CONFIG_DIR` directory.
    config_dir: Option<&'a Path>,
    /// Inclusion backtrace stack `(file, line_1based)`.
    stack: Vec<(String, usize)>,
    /// Active files in current recursion chain.
    active_set: BTreeSet<String>,
    /// Accumulated configuration tag keys.
    defined_keys: BTreeSet<String>,
    /// Set to `true` when any built-in preset is included.
    saw_preset: bool,
}

/// Checks whether `name` refers to a built-in dialect `.conf` or `.words` preset.
///
/// # Arguments
///
/// * `name` - Candidate `.conf` filename.
#[must_use]
pub fn is_builtin_compiler_conf(name: &str) -> bool {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    matches!(
        base,
        "default.conf"
            | "cobol85.conf"
            | "cobol2002.conf"
            | "cobol2014.conf"
            | "ibm.conf"
            | "mf.conf"
            | "bs2000.conf"
            | "acu.conf"
            | "xopen.conf"
            | "rm.conf"
            | "mvs.conf"
            | "ibm-strict.conf"
            | "mf-strict.conf"
            | "acu-strict.conf"
            | "bs2000-strict.conf"
            | "rm-strict.conf"
            | "mvs-strict.conf"
            | "strict.conf"
            | "lax.conf-inc"
            | "runtime_empty.cfg"
    )
}

/// Recursively scans `.conf` `include` / `includeif` directives and collects defined tag names.
///
/// # Arguments
///
/// * `target` - Target `.conf` path.
/// * `optional` - `true` when included via `includeif`.
/// * `ctx` - Mutable `.conf` scan state.
/// * `stderr` - Diagnostic error stream.
fn scan_compiler_conf_tree(
    target: &str,
    optional: bool,
    ctx: &mut CompilerConfScanCtx<'_>,
    stderr: &mut dyn Write,
) -> bool {
    if is_builtin_compiler_conf(target) {
        if let Some(cfg_dir) = ctx.config_dir
            && !cfg_dir.join(target).is_file()
            && !ctx.cwd.join(target).is_file()
        {
            emit_conf_missing(target, &ctx.stack, stderr);
            return false;
        }
        ctx.saw_preset = true;
        return true;
    }
    if ctx.active_set.contains(target) {
        let _ignored = write!(
            stderr,
            "configuration error:{LF}{target}: recursive inclusion{LF}"
        );
        emit_include_backtrace(&ctx.stack, stderr);
        return false;
    }
    let Some(content) = read_conf_or_cfg_file(target, ctx.cwd, ctx.config_dir) else {
        if optional {
            return true;
        }
        emit_conf_missing(target, &ctx.stack, stderr);
        return false;
    };

    ctx.active_set.insert(String::from(target));
    let ok = parse_compiler_conf_lines(target, &content, ctx, stderr);
    ctx.active_set.remove(target);
    ok
}

/// Parses individual lines of a compiler `.conf` file during prevalidation.
///
/// # Arguments
///
/// * `file_label` - Display path of the current `.conf` file.
/// * `content` - Raw file text.
/// * `ctx` - Mutable `.conf` scan state.
/// * `stderr` - Error stream.
fn parse_compiler_conf_lines(
    file_label: &str,
    content: &str,
    ctx: &mut CompilerConfScanCtx<'_>,
    stderr: &mut dyn Write,
) -> bool {
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let uncommented = raw_line.split('#').next().unwrap_or(raw_line).trim();
        if uncommented.is_empty() {
            continue;
        }
        if uncommented == "include" || uncommented == "includeif" {
            let _ignored = write!(
                stderr,
                "configuration error:{LF}{file_label}:{line_no}: invalid configuration tag '{uncommented}'{LF}"
            );
            return false;
        }
        if let Some((is_opt, inc_target)) = split_include_directive(uncommented) {
            ctx.stack.push((String::from(file_label), line_no));
            let ok = scan_compiler_conf_tree(inc_target, is_opt, ctx, stderr);
            let _ignored = ctx.stack.pop();
            if !ok {
                return false;
            }
            continue;
        }
        if let Some((k, _)) = uncommented.split_once(':') {
            ctx.defined_keys.insert(k.trim().to_ascii_lowercase());
        }
    }
    true
}

/// Splits `include "foo"` or `includeif "foo"` into `(is_optional, unquoted_path)`.
///
/// # Arguments
///
/// * `line` - Trimmed uncommented line.
#[must_use]
fn split_include_directive(line: &str) -> Option<(bool, &str)> {
    for (kw, is_opt) in [("includeif", true), ("include", false)] {
        if let Some(rest) = line.strip_prefix(kw)
            && rest.starts_with([' ', TAB, '"', SQ])
        {
            let cleaned = rest.trim().trim_matches('"').trim_matches(SQ);
            if !cleaned.is_empty() {
                return Some((is_opt, cleaned));
            }
        }
    }
    None
}

/// Emits a `No such file or directory` configuration error plus any `include` backtrace.
///
/// # Arguments
///
/// * `missing` - Missing filename.
/// * `stack` - Active inclusion backtrace stack.
/// * `stderr` - Diagnostic error stream.
fn emit_conf_missing(missing: &str, stack: &[(String, usize)], stderr: &mut dyn Write) {
    let _ignored = write!(
        stderr,
        "configuration error:{LF}{missing}: No such file or directory{LF}"
    );
    emit_include_backtrace(stack, stderr);
}

/// Emits reverse `file:line: configuration file was included here` frames.
///
/// # Arguments
///
/// * `stack` - Active inclusion backtrace stack.
/// * `stderr` - Diagnostic error stream.
fn emit_include_backtrace(stack: &[(String, usize)], stderr: &mut dyn Write) {
    for (caller, line_no) in stack.iter().rev() {
        let _ignored = write!(
            stderr,
            "{caller}:{line_no}: configuration file was included here{LF}"
        );
    }
}

/// Reads a `.conf` or `.cfg` file from `cwd` or `config_dir`.
///
/// # Arguments
///
/// * `target` - Relative or absolute path.
/// * `cwd` - Working directory.
/// * `config_dir` - Optional `COB_CONFIG_DIR`.
#[must_use]
fn read_conf_or_cfg_file(target: &str, cwd: &Path, config_dir: Option<&Path>) -> Option<String> {
    let p = Path::new(target);
    if p.is_absolute() {
        return std::fs::read_to_string(p).ok();
    }
    let rel_cwd = cwd.join(p);
    if rel_cwd.is_file() {
        return std::fs::read_to_string(rel_cwd).ok();
    }
    if let Some(dir) = config_dir {
        let in_cfg = dir.join(p);
        if in_cfg.is_file() {
            return std::fs::read_to_string(in_cfg).ok();
        }
    }
    None
}

/// Evaluated `cobcrun` runtime configuration settings (`--runtime-conf`, `-c`, `COB_RUNTIME_CONFIG`).
#[derive(Debug, Clone)]
pub struct EvaluatedRuntimeConfig {
    /// Display path of the primary runtime configuration file (`runtime.cfg`, `runtime_empty.cfg`, or `-c` path).
    pub active_config_file: String,
    /// Preloaded module names (`COB_PRE_LOAD` + `pre_load`).
    pub preloads: Vec<String>,
    /// Dynamic library search directories (`COB_LIBRARY_PATH` + `library_path` + `-M`).
    pub search_dirs: Vec<PathBuf>,
    /// Whether `COB_PHYSICAL_CANCEL` / `physical_cancel` is active (`(enabled, source_label)`).
    pub physical_cancel: (bool, String),
    /// Evaluated `COB_EXIT_MSG` string (after `${var:-default}` / `${var:default}` expansion).
    pub exit_msg: String,
    /// Effective environment map (caller env + `setenv` - `unsetenv`).
    pub effective_env: BTreeMap<String, String>,
}

#[cfg(windows)]
/// Host [`coblang_common::TargetOsFamily`] selector for runtime `.cfg` and tool discovery on Windows.
pub(crate) const HOST_RUNTIME_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::Windows;
#[cfg(not(windows))]
/// Host [`coblang_common::TargetOsFamily`] selector for runtime `.cfg` and tool discovery on Unix.
pub(crate) const HOST_RUNTIME_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::Linux;

/// Resolves the effective runtime [`coblang_common::TargetOsFamily`] for `cobcrun` configuration checks.
///
/// Selects [`coblang_common::TargetOsFamily::Linux`] (POSIX `':'` path-list separator) whenever
/// `cwd` or `COB_CONFIG_DIR` contains a WebAssembly cross-target marker (`wasm_target.txt`), and
/// falls back to `host_os` otherwise.
///
/// # Arguments
///
/// * `env_vars` - Ambient `(KEY, VALUE)` environment slice.
/// * `cwd` - Working directory.
/// * `host_os` - Host [`coblang_common::TargetOsFamily`].
#[must_use]
pub fn effective_runtime_config_os_family(
    env_vars: &[(String, String)],
    cwd: &Path,
    host_os: coblang_common::TargetOsFamily,
) -> coblang_common::TargetOsFamily {
    let has_cwd_wasm = cwd.join("_coblang_cfg").join("wasm_target.txt").is_file();
    let has_cfg_wasm = env_vars
        .iter()
        .rfind(|(k, _)| k == "COB_CONFIG_DIR")
        .map(|(_, v)| v.as_str())
        .filter(|s| !s.is_empty())
        .is_some_and(|dir| cwd.join(dir).join("wasm_target.txt").is_file());
    if has_cwd_wasm || has_cfg_wasm {
        coblang_common::TargetOsFamily::Linux
    } else {
        host_os
    }
}

/// Loads, validates, and merges environment variables and `.cfg` files for `cobcrun`.
///
/// # Arguments
///
/// * `explicit_cfg` - Optional `-c <file>` / `--config=<file>` path.
/// * `env_vars` - Ambient `(KEY, VALUE)` environment slice.
/// * `cwd` - Working directory.
/// * `stderr` - Error stream receiving `configuration error:` diagnostics.
pub fn evaluate_runtime_config(
    explicit_cfg: Option<&str>,
    env_vars: &[(String, String)],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> Option<EvaluatedRuntimeConfig> {
    let eff_os = effective_runtime_config_os_family(env_vars, cwd, HOST_RUNTIME_OS_FAMILY);
    evaluate_runtime_config_for_os(explicit_cfg, env_vars, cwd, eff_os, stderr)
}

/// Loads, validates, and merges environment variables and `.cfg` files for `cobcrun` under `host_os`.
///
/// # Arguments
///
/// * `explicit_cfg` - Optional `-c <file>` / `--config=<file>` path.
/// * `env_vars` - Ambient `(KEY, VALUE)` environment slice.
/// * `cwd` - Working directory.
/// * `host_os` - Target OS family controlling `PATHSEP` (`';'` on Windows, `':'` on Unix) in `trace_file` checks.
/// * `stderr` - Error stream receiving `configuration error:` diagnostics.
pub fn evaluate_runtime_config_for_os(
    explicit_cfg: Option<&str>,
    env_vars: &[(String, String)],
    cwd: &Path,
    host_os: coblang_common::TargetOsFamily,
    stderr: &mut dyn Write,
) -> Option<EvaluatedRuntimeConfig> {
    let env_map: BTreeMap<String, String> = env_vars.iter().cloned().collect();
    let config_dir = env_map
        .get("COB_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(|s| cwd.join(s));

    if let Some(cfg_dir_str) = env_map.get("COB_CONFIG_DIR")
        && !cfg_dir_str.is_empty()
        && !cwd.join(cfg_dir_str).is_dir()
    {
        let _ignored = write!(
            stderr,
            "libcob: warning: '{cfg_dir_str}' is not a directory, defaulting COB_CONFIG_DIR{LF}"
        );
    }

    let mut preloads: Vec<String> = Vec::new();
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(lp) = env_map.get("COB_LIBRARY_PATH") {
        for part in coblang_dynload::split_cobol_search_path_list(lp) {
            search_dirs.push(cwd.join(part));
        }
    }
    if let Some(pl) = env_map.get("COB_PRE_LOAD") {
        for part in coblang_dynload::split_cobol_search_path_list(pl) {
            preloads.push(part.to_string_lossy().into_owned());
        }
    }

    let (active_cfg_name, must_exist) = explicit_cfg.map_or_else(
        || {
            if let Some(rt_env) = env_map.get("COB_RUNTIME_CONFIG")
                && !rt_env.is_empty()
            {
                (strip_return_path_wrapper(rt_env), false)
            } else {
                (String::from("runtime.cfg"), false)
            }
        },
        |exp| (strip_return_path_wrapper(exp), true),
    );

    let path_list_sep = if host_os == coblang_common::TargetOsFamily::Windows {
        ';'
    } else {
        ':'
    };
    let mut load_ctx = RuntimeCfgLoadCtx {
        cwd,
        config_dir: config_dir.as_deref(),
        stack: Vec::new(),
        active_set: BTreeSet::new(),
        env_map,
        preloads,
        search_dirs,
        phys_cancel: (false, String::from("default")),
        path_list_sep,
        diag_errors: Vec::new(),
    };

    if !load_runtime_cfg_recursive(&active_cfg_name, !must_exist, &mut load_ctx, stderr) {
        return None;
    }
    if !load_ctx.diag_errors.is_empty() {
        let _ignored = write!(stderr, "configuration error:{LF}");
        for err_line in &load_ctx.diag_errors {
            let _ignored = write!(stderr, "{err_line}{LF}");
        }
        return None;
    }

    if let Some(env_pc) = load_ctx.env_map.get("COB_PHYSICAL_CANCEL")
        && let Some(b) = parse_runtime_bool(env_pc)
    {
        load_ctx.phys_cancel = (b, String::from("COB_PHYSICAL_CANCEL"));
    }

    let raw_exit_msg = load_ctx
        .env_map
        .get("COB_EXIT_MSG")
        .cloned()
        .unwrap_or_else(|| String::from("end of program, please press a key to exit"));
    let exit_msg = expand_runtime_env_template(&raw_exit_msg, &load_ctx.env_map);

    Some(EvaluatedRuntimeConfig {
        active_config_file: active_cfg_name,
        preloads: load_ctx.preloads,
        search_dirs: load_ctx.search_dirs,
        physical_cancel: load_ctx.phys_cancel,
        exit_msg,
        effective_env: load_ctx.env_map,
    })
}

/// Mutable state threaded through recursive `cobcrun` `.cfg` evaluation.
struct RuntimeCfgLoadCtx<'a> {
    /// Working directory.
    cwd: &'a Path,
    /// Optional `COB_CONFIG_DIR` directory.
    config_dir: Option<&'a Path>,
    /// Inclusion backtrace stack `(file, line_1based)`.
    stack: Vec<(String, usize)>,
    /// Active files in current recursion chain.
    active_set: BTreeSet<String>,
    /// Effective environment variables.
    env_map: BTreeMap<String, String>,
    /// Preloaded module names.
    preloads: Vec<String>,
    /// Module search directories.
    search_dirs: Vec<PathBuf>,
    /// `(enabled, source)` state for `physical_cancel`.
    phys_cancel: (bool, String),
    /// Platform path-list separator (`';'` on Windows, `':'` on Unix) forbidden in `trace_file`.
    path_list_sep: char,
    /// Accumulated tag validation errors.
    diag_errors: Vec<String>,
}

/// Recursively loads and validates a `cobcrun` `.cfg` file.
///
/// # Arguments
///
/// * `target` - Target `.cfg` path.
/// * `optional` - `true` when missing `target` is permitted (`includeif` or default config).
/// * `ctx` - Mutable `.cfg` evaluation state.
/// * `stderr` - Diagnostic error stream.
fn load_runtime_cfg_recursive(
    target: &str,
    optional: bool,
    ctx: &mut RuntimeCfgLoadCtx<'_>,
    stderr: &mut dyn Write,
) -> bool {
    if ctx.active_set.contains(target) {
        let _ignored = write!(
            stderr,
            "configuration error:{LF}{target}: recursive inclusion{LF}"
        );
        emit_include_backtrace(&ctx.stack, stderr);
        return false;
    }
    let Some(content) = read_conf_or_cfg_file(target, ctx.cwd, ctx.config_dir) else {
        if optional
            || Path::new(target).file_name().and_then(|s| s.to_str()) == Some("runtime_empty.cfg")
        {
            return true;
        }
        emit_conf_missing(target, &ctx.stack, stderr);
        return false;
    };

    ctx.active_set.insert(String::from(target));
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let uncommented = raw_line.split('#').next().unwrap_or(raw_line).trim();
        if uncommented.is_empty() {
            continue;
        }
        if uncommented == "include" || uncommented == "includeif" {
            let _ignored = write!(
                stderr,
                "configuration error:{LF}{target}:{line_no}: '{uncommented}' without a value!{LF}"
            );
            ctx.active_set.remove(target);
            return false;
        }
        if let Some((is_opt, inc_name)) = split_include_directive(uncommented) {
            ctx.stack.push((String::from(target), line_no));
            let sub_ok = load_runtime_cfg_recursive(inc_name, is_opt, ctx, stderr);
            let _ignored = ctx.stack.pop();
            if !sub_ok {
                ctx.active_set.remove(target);
                return false;
            }
            continue;
        }
        apply_runtime_cfg_entry(target, line_no, uncommented, ctx);
    }
    ctx.active_set.remove(target);
    true
}

/// Validates and applies a single `key value` entry inside a runtime `.cfg` file.
///
/// # Arguments
///
/// * `file_label` - Display path of the `.cfg` file.
/// * `line_no` - 1-based line number.
/// * `line` - Trimmed uncommented line text.
/// * `ctx` - Mutable `.cfg` evaluation state.
fn apply_runtime_cfg_entry(
    file_label: &str,
    line_no: usize,
    line: &str,
    ctx: &mut RuntimeCfgLoadCtx<'_>,
) {
    let (raw_key, raw_val) = match line.split_once([' ', TAB, ':', '=']) {
        Some((k, v)) => {
            let stripped = v.trim_start_matches([' ', TAB, ':', '=']).trim();
            (k.trim(), stripped.trim_matches('"').trim_matches(SQ))
        }
        None => (line.trim(), ""),
    };
    let key = raw_key.to_ascii_lowercase();
    match key.as_str() {
        "setenv" => {
            if let Some((ek, ev)) = raw_val.split_once(['=', ' ', TAB])
                && !ek.trim().is_empty()
            {
                let clean_ev = ev
                    .trim_start_matches(['=', ' ', TAB])
                    .trim()
                    .trim_matches('"')
                    .trim_matches(SQ);
                ctx.env_map
                    .insert(ek.trim().to_owned(), clean_ev.to_owned());
            } else {
                ctx.diag_errors.push(format!(
                    "{file_label}:{line_no}: WARNING - '{line}' without a value - ignored!"
                ));
            }
        }
        "unsetenv" => {
            if raw_val.is_empty() {
                ctx.diag_errors.push(format!(
                    "{file_label}:{line_no}: WARNING - '{line}' without a value - ignored!"
                ));
            } else {
                ctx.env_map.remove(raw_val);
            }
        }
        "pre_load" | "cob_pre_load" => {
            for item in coblang_dynload::split_cobol_search_path_list(raw_val) {
                ctx.preloads.push(item.to_string_lossy().into_owned());
            }
        }
        "library_path" | "cob_library_path" => {
            for item in coblang_dynload::split_cobol_search_path_list(raw_val) {
                ctx.search_dirs.push(ctx.cwd.join(item));
            }
        }
        _ => validate_known_runtime_tag(file_label, line_no, (&key, raw_val, line), ctx),
    }
}

/// Known runtime `.cfg` tags accepted by `validate_known_runtime_tag`.
const KNOWN_MISC_TAGS: &[&str] = &[
    "alias",
    "physical_cancel",
    "load_case",
    "varseq_format",
    "sort_chunk",
    "sort_memory",
    "trace_file",
    "trace_format",
    "core_on_error",
    "core_filename",
    "dump_file",
    "dump_width",
    "display_print_pipe",
    "display_print_file",
    "display_punch_file",
    "exit_wait",
    "exit_msg",
    "line_trace",
    "file_path",
    "ls_nulls",
    "ls_fixed",
    "ls_validate",
    "ls_split",
    "sync",
    "focus_mode",
];

/// Validates typed runtime configuration tags (`physical_cancel`, `load_case`, `varseq_format`, `sort_chunk`, `sort_memory`, `trace_file`).
///
/// # Arguments
///
/// * `file_label` - Display path of the `.cfg` file.
/// * `line_no` - 1-based line number.
/// * `kv_line` - Tuple of `(lowercase_key, trimmed_val, raw_line)`.
/// * `ctx` - Mutable `.cfg` evaluation state.
fn validate_known_runtime_tag(
    file_label: &str,
    line_no: usize,
    kv_line: (&str, &str, &str),
    ctx: &mut RuntimeCfgLoadCtx<'_>,
) {
    let (key, val, raw_line) = kv_line;
    if !KNOWN_MISC_TAGS.contains(&key) {
        ctx.diag_errors.push(format!(
            "{file_label}:{line_no}: unknown configuration tag '{key}'"
        ));
        return;
    }
    if val.is_empty() {
        ctx.diag_errors.push(format!(
            "{file_label}:{line_no}: WARNING - '{raw_line}' without a value - ignored!"
        ));
        return;
    }
    match key {
        "physical_cancel" => match parse_runtime_bool(val) {
            Some(b) => ctx.phys_cancel = (b, String::from("physical_cancel")),
            None => ctx.diag_errors.push(format!(
                "{file_label}:{line_no}: invalid value '{val}' for configuration tag 'physical_cancel';{LF}{TAB}should be one of the following values: true, false"
            )),
        },
        "load_case" => {
            if !matches!(val.to_ascii_lowercase().as_str(), "0" | "1" | "2" | "lower" | "upper") {
                ctx.diag_errors.push(format!(
                    "{file_label}:{line_no}: invalid value '{val}' for configuration tag 'load_case';{LF}{TAB}should be one of the following values: LOWER(1), UPPER(2), not set(0)"
                ));
            }
        }
        "varseq_format" => {
            if !matches!(
                val.to_ascii_lowercase().as_str(),
                "0" | "1" | "2" | "3" | "mf" | "gc" | "gc3" | "b4" | "b32" | "l4" | "l32"
            ) {
                ctx.diag_errors.push(format!(
                    "{file_label}:{line_no}: invalid value '{val}' for configuration tag 'varseq_format';{LF}{TAB}should be one of the following values: 0, 1, 2, 3, mf, gc, gc3, b4, b32, l4, l32"
                ));
            }
        }
        "sort_chunk" => match parse_byte_size_spec(val) {
            Some(bytes) if bytes >= 131_072 => {}
            _ => ctx.diag_errors.push(format!(
                "{file_label}:{line_no}: invalid value '{val}' for configuration tag 'sort_chunk';{LF}{TAB}minimum value: 131072"
            )),
        },
        "sort_memory" => match parse_byte_size_spec(val) {
            Some(bytes) if bytes <= 4_294_967_294 => {}
            _ => ctx.diag_errors.push(format!(
                "{file_label}:{line_no}: invalid value '{val}' for configuration tag 'sort_memory';{LF}{TAB}maximum value: 4294967294"
            )),
        },
        "trace_file" if val.contains(ctx.path_list_sep) => {
            let sep = ctx.path_list_sep;
            ctx.diag_errors.push(format!(
                "{file_label}:{line_no}: invalid value '{val}' for configuration tag 'trace_file';{LF}{TAB}should not contain '{sep}'"
            ));
        }
        _ => {}
    }
}

/// Parses boolean configuration strings (`true`/`yes`/`on`/`1` vs `false`/`no`/`off`/`0`).
///
/// # Arguments
///
/// * `val` - Raw boolean string.
#[must_use]
pub fn parse_runtime_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "y" | "on" | "1" => Some(true),
        "false" | "no" | "n" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Parses byte-size strings with optional `K` / `M` / `G` binary multipliers.
///
/// # Arguments
///
/// * `val` - Raw byte size string (e.g. `"4K"`, `"128M"`, `"4G"`).
#[must_use]
fn parse_byte_size_spec(val: &str) -> Option<u64> {
    let trimmed = val.trim();
    let (digits, mult) = trimmed.strip_suffix(['K', 'k']).map_or_else(
        || {
            trimmed.strip_suffix(['M', 'm']).map_or_else(
                || {
                    trimmed
                        .strip_suffix(['G', 'g'])
                        .map_or((trimmed, 1_u64), |d| (d, 1024_u64 * 1024 * 1024))
                },
                |d| (d, 1024_u64 * 1024),
            )
        },
        |d| (d, 1024_u64),
    );
    digits
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
}

/// Expands `${VAR}`, `${VAR:-default}`, and `${VAR:default}` placeholders against `env_map`.
///
/// # Arguments
///
/// * `template` - Raw string containing optional `${...}` substitutions.
/// * `env_map` - Active environment map.
#[must_use]
pub fn expand_runtime_env_template(template: &str, env_map: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find("${") {
        let prefix = rest.get(..pos).unwrap_or_default();
        out.push_str(prefix);
        let after_open = rest.get(pos + 2..).unwrap_or_default();
        if let Some(close_idx) = after_open.find('}') {
            let expr = after_open.get(..close_idx).unwrap_or_default();
            let (var_name, fallback) = if let Some((v, fb)) = expr.split_once(":-") {
                (v, fb)
            } else if let Some((v, fb)) = expr.split_once(':') {
                (v, fb)
            } else {
                (expr, "")
            };
            let resolved = env_map
                .get(var_name)
                .filter(|s| !s.is_empty())
                .map_or(fallback, String::as_str);
            out.push_str(resolved);
            rest = after_open.get(close_idx + 1..).unwrap_or_default();
        } else {
            out.push_str("${");
            rest = after_open;
        }
    }
    out.push_str(rest);
    _ = BS;
    out
}

/// Renders the `cobcrun --runtime-conf` (`-r`) report to `stdout`.
///
/// # Arguments
///
/// * `cfg` - Validated [`EvaluatedRuntimeConfig`].
/// * `stdout` - Output stream.
pub fn write_runtime_conf_report(cfg: &EvaluatedRuntimeConfig, stdout: &mut dyn Write) {
    let pc_yes_no = if cfg.physical_cancel.0 { "yes" } else { "no" };
    let pc_origin = if cfg.physical_cancel.1 == "default" {
        String::from("(default)")
    } else {
        format!("(set by {})", cfg.physical_cancel.1)
    };
    let _ignored = write!(stdout, "GnuCOBOL / coblang runtime configuration{LF}");
    let _ignored = write!(stdout, " via  {}{LF}{LF}", cfg.active_config_file);
    let _ignored = write!(
        stdout,
        " CALL configuration{LF}  : COB_PHYSICAL_CANCEL  (physical_cancel) : {pc_yes_no}  {pc_origin}{LF}"
    );
    let _ignored = write!(
        stdout,
        " Screen I/O configuration{LF}  : COB_EXIT_MSG         (exit_msg)        : '{}'  {LF}",
        cfg.exit_msg
    );
}
