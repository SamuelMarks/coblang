//! Cohesive `autotest_scanner` submodule for `gnucobol`.

use super::manifest_emitter::{
    append_diff_file_expectation, apply_sed_template, build_cc_step, build_cobc_step,
    build_run_step, finalize_setup_group, has_cobol_ext, resolve_at_output, split_env_and_tokens,
};
use super::{M4ArgQuoting, M4MacroCall, SetupGroupBuilder, shell_like_split};
use coblang_common::{
    Capability, CoblangError, DiagnosticSeverity, ExpectedDiagnostic, Result, TestManifest,
    TestStep, WorkspaceFile,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Decodes Autoconf quadrigraphs (`@%:@`, `@S|@`, `@<:@`, `@:>@`, `@&t@`, `@@`) in `text`.
///
/// # Arguments
///
/// * `text` - Raw Autotest string potentially containing quadrigraph sequences.
#[must_use]
pub fn decode_quadrigraphs(text: &str) -> String {
    text.replace("@%:@", "#")
        .replace("@S|@", "$")
        .replace("@<:@", "[")
        .replace("@:>@", "]")
        .replace("@&t@", "")
        .replace("@@", "@")
}

/// Parses all M4 macro calls of interest from an Autotest `.at` source text.
///
/// # Arguments
///
/// * `source` - Full UTF-8 text of the `.at` file.
/// * `source_file` - Filename used for [`CoblangError::ImportParse`] diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::ImportParse`] if nested `[...]` or `(...)` delimiters are unbalanced.
pub fn parse_m4_calls(source: &str, source_file: &str) -> Result<Vec<M4MacroCall>> {
    let bytes = source.as_bytes();
    let mut calls = Vec::new();
    let mut macros: BTreeMap<String, String> = BTreeMap::new();
    let mut i = 0;
    let mut line = 1_u32;

    while let Some(&b) = bytes.get(i) {
        if b == 0x0A {
            line += 1;
            i += 1;
        } else if b == b'#' {
            while bytes.get(i).is_some_and(|&c| c != 0x0A) {
                i += 1;
            }
        } else if b == b'[' {
            let (_, next_i, next_ln) = read_m4_bracketed(source, i, line, source_file)?;
            i = next_i;
            line = next_ln;
        } else if is_ident_start(b) {
            let start = i;
            while bytes.get(i).copied().is_some_and(is_ident_continue) {
                i += 1;
            }
            let ident = &source[start..i];
            if ident == "dnl" {
                while bytes.get(i).is_some_and(|&c| c != 0x0A) {
                    i += 1;
                }
            } else if ident == "sed" {
                let cmd_line = line;
                while bytes.get(i).is_some_and(|&c| c != 0x0A) {
                    i += 1;
                }
                let raw_cmd = decode_quadrigraphs(&unquote_m4_once(source[start..i].trim()));
                calls.push(M4MacroCall {
                    name: String::from("RAW_SHELL"),
                    args: vec![raw_cmd],
                    line: cmd_line,
                });
            } else if bytes.get(i) == Some(&b'(') && is_tracked_macro(ident, &macros) {
                let call_line = line;
                let (args, next_i, next_ln) = read_m4_arg_list(source, i, line, source_file)?;
                i = next_i;
                line = next_ln;
                handle_parsed_call(ident, args, call_line, source_file, &mut macros, &mut calls)?;
            } else if ident == "AT_CLEANUP" {
                calls.push(M4MacroCall {
                    name: String::from("AT_CLEANUP"),
                    args: Vec::new(),
                    line,
                });
            }
        } else {
            i += 1;
        }
    }
    Ok(calls)
}

/// Checks whether `ident` is an Autotest macro or user-defined `m4_define` macro to parse.
///
/// # Arguments
///
/// * `ident` - Candidate identifier preceding `(`.
/// * `macros` - Currently registered `m4_define` macros.
#[must_use]
pub(super) fn is_tracked_macro(ident: &str, macros: &BTreeMap<String, String>) -> bool {
    ident.starts_with("AT_") || ident == "m4_define" || macros.contains_key(ident)
}

/// Records `m4_define`, expands user-defined macros (`MANUAL_CHECK`), or pushes [`M4MacroCall`].
///
/// # Arguments
///
/// * `ident` - Invoked macro name.
/// * `args` - Decoded argument list.
/// * `call_line` - Starting line number.
/// * `source_file` - Filename for error reporting.
/// * `macros` - Active `m4_define` dictionary.
/// * `calls` - Output call vector.
///
/// # Errors
///
/// Propagates parse errors from expanded macro bodies.
pub(super) fn handle_parsed_call(
    ident: &str,
    args: Vec<String>,
    call_line: u32,
    source_file: &str,
    macros: &mut BTreeMap<String, String>,
    calls: &mut Vec<M4MacroCall>,
) -> Result<()> {
    if ident == "m4_define" {
        if let (Some(name), Some(body)) = (args.first(), args.get(1)) {
            macros.insert(decode_quadrigraphs(name), decode_quadrigraphs(body));
        }
        return Ok(());
    }
    if let Some(template) = macros.get(ident).cloned() {
        let quad_args: Vec<String> = args.iter().map(|a| decode_quadrigraphs(a)).collect();
        let expanded = expand_positional_params(&template, &quad_args);
        let mut nested = parse_m4_calls(&expanded, source_file)?;
        for c in &mut nested {
            c.line = call_line;
        }
        calls.extend(nested);
        return Ok(());
    }
    let decoded_args = args
        .into_iter()
        .enumerate()
        .map(|(idx, arg)| {
            let is_double_bracketed_check_io = ident == "AT_CHECK"
                && (idx == 2 || idx == 3)
                && arg.starts_with('[')
                && (arg.ends_with(']') || arg.ends_with("]\n"));
            if (ident == "AT_DATA" && idx == 1) || is_double_bracketed_check_io {
                decode_quadrigraphs(&unquote_m4_once(&arg))
            } else {
                decode_quadrigraphs(&arg)
            }
        })
        .collect();
    calls.push(M4MacroCall {
        name: String::from(ident),
        args: decoded_args,
        line: call_line,
    });
    Ok(())
}

/// Strips one layer of M4 `[...]` quote brackets across a first-pass M4 argument string.
///
/// # Arguments
///
/// * `raw` - First-pass M4 argument string prior to quadrigraph decoding.
#[must_use]
pub(super) fn unquote_m4_once(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0_usize;
    for ch in raw.chars() {
        if ch == '[' {
            if depth > 0 {
                out.push('[');
            }
            depth += 1;
        } else if ch == ']' {
            depth = depth.saturating_sub(1);
            if depth > 0 {
                out.push(']');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Substitutes `$1`..`$9` positional M4 arguments inside `template`, wrapping in `[...]` safely.
///
/// # Arguments
///
/// * `template` - Macro body from `m4_define`.
/// * `args` - Supplied call arguments.
#[must_use]
pub(super) fn expand_positional_params(template: &str, args: &[String]) -> String {
    let mut out = String::from(template);
    for idx in (1..=9).rev() {
        let needle = format!("${idx}");
        let raw_val = args.get(idx - 1).map_or("", String::as_str);
        let safe_val = raw_val.replace('[', "@<:@").replace(']', "@:>@");
        out = out.replace(&needle, &safe_val);
    }
    out
}

/// Reads a balanced `[...]` M4 quoted block starting at `open_idx` (`source.as_bytes()[open_idx] == b'['`).
///
/// # Arguments
///
/// * `source` - Full `.at` source string.
/// * `open_idx` - Byte offset of the opening `[`.
/// * `start_line` - Line number at `open_idx`.
/// * `source_file` - Filename for error reporting.
///
/// # Errors
///
/// Returns [`CoblangError::ImportParse`] if EOF is reached before the matching `]`.
pub(super) fn read_m4_bracketed(
    source: &str,
    open_idx: usize,
    start_line: u32,
    source_file: &str,
) -> Result<(String, usize, u32)> {
    let bytes = source.as_bytes();
    let mut depth = 1_usize;
    let mut i = open_idx + 1;
    let mut line = start_line;
    while let Some(&b) = bytes.get(i) {
        if b == 0x0A {
            line += 1;
        } else if b == b'[' {
            depth += 1;
        } else if b == b']' {
            depth -= 1;
            if depth == 0 {
                return Ok((String::from(&source[open_idx + 1..i]), i + 1, line));
            }
        }
        i += 1;
    }
    Err(CoblangError::ImportParse {
        source_file: std::path::PathBuf::from(source_file),
        line: coblang_common::LineNumber::from_one_based_clamped(start_line as usize),
        message: String::from("unterminated M4 `[` block"),
    })
}

/// Reads a `(arg1, arg2, ...)` M4 argument list handling nested `[...]` and `(...)`.
///
/// # Arguments
///
/// * `source` - Full `.at` source string.
/// * `open_paren` - Byte offset of the opening `(`.
/// * `start_line` - Line number at `open_paren`.
/// * `source_file` - Filename for error reporting.
///
/// # Errors
///
/// Returns [`CoblangError::ImportParse`] if `(` or an inner `[` is unterminated.
pub(super) fn read_m4_arg_list(
    source: &str,
    open_paren: usize,
    start_line: u32,
    source_file: &str,
) -> Result<(Vec<String>, usize, u32)> {
    let bytes = source.as_bytes();
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut paren_depth = 1_usize;
    let mut quoting = M4ArgQuoting::Unbracketed;
    let mut i = open_paren + 1;
    let mut line = start_line;

    while let Some(&b) = bytes.get(i) {
        if b == b'[' {
            let (inner, next_i, next_ln) = read_m4_bracketed(source, i, line, source_file)?;
            cur.push_str(&inner);
            quoting = M4ArgQuoting::Bracketed;
            i = next_i;
            line = next_ln;
            continue;
        }
        if b == b'#' {
            while bytes.get(i).is_some_and(|&c| c != 0x0A) {
                i += 1;
            }
            continue;
        }
        if b == 0x0A {
            line += 1;
        }
        if b == b'(' {
            paren_depth += 1;
            cur.push('(');
        } else if b == b')' {
            paren_depth -= 1;
            if paren_depth == 0 {
                if !args.is_empty() || !cur.is_empty() || quoting == M4ArgQuoting::Bracketed {
                    push_m4_arg(&mut args, &mut cur, quoting);
                }
                return Ok((args, i + 1, line));
            }
            cur.push(')');
        } else if b == b',' && paren_depth == 1 {
            push_m4_arg(&mut args, &mut cur, quoting);
            quoting = M4ArgQuoting::Unbracketed;
        } else if !(cur.is_empty()
            && quoting == M4ArgQuoting::Unbracketed
            && b.is_ascii_whitespace())
        {
            cur.push(char::from(b));
        }
        i += 1;
    }

    Err(CoblangError::ImportParse {
        source_file: std::path::PathBuf::from(source_file),
        line: coblang_common::LineNumber::from_one_based_clamped(start_line as usize),
        message: String::from("unterminated M4 `(` argument list"),
    })
}

/// Finalizes one argument in an M4 argument list, preserving exact content when `[...]` was used.
///
/// # Arguments
///
/// * `args` - Output argument list.
/// * `cur` - Accumulated current argument text.
/// * `quoting` - Quoting mode observed for the argument.
pub(super) fn push_m4_arg(args: &mut Vec<String>, cur: &mut String, quoting: M4ArgQuoting) {
    let raw = std::mem::take(cur);
    match quoting {
        M4ArgQuoting::Bracketed => args.push(raw),
        M4ArgQuoting::Unbracketed => args.push(String::from(raw.trim())),
    }
}

/// Checks if `b` can start an M4 macro identifier.
///
/// # Arguments
///
/// * `b` - ASCII byte to classify.
pub(super) const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

/// Checks if `b` can continue an M4 macro identifier.
///
/// # Arguments
///
/// * `b` - ASCII byte to classify.
pub(super) const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Extracts `cobc` expected error and warning diagnostics from an `AT_CHECK` stderr expectation.
///
/// # Arguments
///
/// * `stderr_text` - Expected stderr string from `AT_CHECK`.
#[must_use]
pub fn extract_cobc_expected_diagnostics(stderr_text: &str) -> Vec<ExpectedDiagnostic> {
    let mut diags = Vec::new();
    for line in stderr_text.lines() {
        if let Some((prefix, msg)) = line.split_once(": error:") {
            let (file, ln) = split_cobc_file_line(prefix);
            diags.push(ExpectedDiagnostic {
                file,
                line: ln,
                severity: DiagnosticSeverity::Error,
                message_pattern: String::from(msg.trim()),
            });
        } else if let Some((prefix, msg)) = line.split_once(": warning:") {
            let (file, ln) = split_cobc_file_line(prefix);
            diags.push(ExpectedDiagnostic {
                file,
                line: ln,
                severity: DiagnosticSeverity::Warning,
                message_pattern: String::from(msg.trim()),
            });
        }
    }
    diags
}

/// Splits a `cobc` `"prog.cob:12"` prefix into `(file, Option<line>)`.
///
/// # Arguments
///
/// * `prefix` - Substring before `: error:` or `: warning:`.
#[must_use]
pub(super) fn split_cobc_file_line(prefix: &str) -> (String, Option<u32>) {
    if let Some((file, ln_str)) = prefix.rsplit_once(':')
        && let Ok(ln) = ln_str.trim().parse::<u32>()
    {
        return (String::from(file.trim()), Some(ln));
    }
    (String::from(prefix.trim()), None)
}

/// Converts a single `.at` file (with optional `prelude` macro text like `testsuite_manual.at`) into [`TestManifest`] entries.
///
/// # Arguments
///
/// * `at_path` - Path to the `.at` file on disk.
/// * `file_stem` - Canonical stem name (e.g., `"syn_move"`).
/// * `upstream_rel` - Upstream repo-relative path for `Provenance`.
/// * `prelude` - Optional M4 macro prelude prepended before parsing (e.g., `MANUAL_CHECK`).
///
/// # Errors
///
/// Propagates I/O or M4 syntax errors.
pub fn import_autotest_file(
    at_path: &Path,
    file_stem: &str,
    upstream_rel: &str,
    prelude: &str,
) -> Result<Vec<TestManifest>> {
    let body = std::fs::read_to_string(at_path)?;
    let full = if prelude.is_empty() {
        body
    } else {
        format!("{prelude}\u{000a}{body}")
    };
    let dot = Path::new(".");
    let parent_dir = at_path.parent().unwrap_or(dot);
    let templates = load_sibling_cob_templates(parent_dir)?;
    let calls = parse_m4_calls(&full, upstream_rel)?;
    build_manifests_from_calls(&calls, file_stem, upstream_rel, &templates)
}

/// Loads `*.cob` template files residing alongside `.at` scripts (e.g., `numeric-display.cob`, `numeric-dump.cob`).
///
/// # Arguments
///
/// * `dir` - Parent directory of the `.at` file.
///
/// # Errors
///
/// Propagates directory or template file read errors.
pub(super) fn load_sibling_cob_templates(dir: &Path) -> Result<BTreeMap<String, String>> {
    std::fs::read_dir(dir)
        .and_then(Iterator::collect::<std::io::Result<Vec<_>>>)
        .map_err(CoblangError::from)
        .and_then(|entries| {
            let mut map = BTreeMap::new();
            for entry in entries {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "cob") {
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    map.insert(name, std::fs::read_to_string(&path)?);
                }
            }
            Ok(map)
        })
}

/// Groups a linear [`M4MacroCall`] stream into `AT_SETUP ... AT_CLEANUP` [`TestManifest`] items.
///
/// # Arguments
///
/// * `calls` - Parsed M4 macro invocations.
/// * `file_stem` - Stem of the `.at` file.
/// * `upstream_rel` - Upstream repo-relative path.
/// * `templates` - Sibling `.cob` template map keyed by filename.
///
/// # Errors
///
/// Returns [`CoblangError::ImportParse`] if `AT_SETUP` blocks are nested or unterminated.
pub(super) fn build_manifests_from_calls(
    calls: &[M4MacroCall],
    file_stem: &str,
    upstream_rel: &str,
    templates: &BTreeMap<String, String>,
) -> Result<Vec<TestManifest>> {
    let mut out = Vec::new();
    let mut active: Option<SetupGroupBuilder<'_>> = None;
    let mut ordinal = 0_usize;

    for call in calls {
        if call.name == "AT_SETUP" {
            if active.is_some() {
                return Err(CoblangError::ImportParse {
                    source_file: std::path::PathBuf::from(upstream_rel),
                    line: coblang_common::LineNumber::from_one_based_clamped(call.line as usize),
                    message: String::from("nested AT_SETUP before AT_CLEANUP"),
                });
            }
            ordinal += 1;
            let mut caps = BTreeSet::new();
            if file_stem == "run_manual_screen" {
                caps.insert(Capability::CursesPty);
            }
            active = Some(SetupGroupBuilder {
                ordinal,
                title: call.args.first().cloned().unwrap_or_default(),
                line: call.line,
                files: Vec::new(),
                known_files: BTreeSet::new(),
                named_outputs: BTreeMap::new(),
                exported_env: Vec::new(),
                steps: Vec::new(),
                capabilities: caps,
                xfail_reason: None,
                skip_reason: None,
                cobol_text_upper: String::new(),
                templates,
            });
            continue;
        }

        if call.name == "AT_CLEANUP" {
            let Some(group) = active.take() else {
                return Err(CoblangError::ImportParse {
                    source_file: std::path::PathBuf::from(upstream_rel),
                    line: coblang_common::LineNumber::from_one_based_clamped(call.line as usize),
                    message: String::from("AT_CLEANUP without matching AT_SETUP"),
                });
            };
            out.push(finalize_setup_group(group, file_stem, upstream_rel));
            continue;
        }

        if let Some(group) = active.as_mut() {
            apply_group_call(group, call);
        }
    }

    if let Some(unclosed) = active {
        return Err(CoblangError::ImportParse {
            source_file: std::path::PathBuf::from(upstream_rel),
            line: coblang_common::LineNumber::from_one_based_clamped(unclosed.line as usize),
            message: String::from("unterminated AT_SETUP at end of file"),
        });
    }

    Ok(out)
}

/// Applies `AT_DATA`, `AT_SKIP_IF`, `AT_XFAIL_IF`, `AT_CHECK`, or `RAW_SHELL` inside an active `AT_SETUP` block.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `call` - Macro call inside the group.
pub(super) fn apply_group_call(group: &mut SetupGroupBuilder<'_>, call: &M4MacroCall) {
    match call.name.as_str() {
        "AT_DATA" => {
            if let (Some(fname), Some(body)) = (call.args.first(), call.args.get(1)) {
                let clean_name = fname.trim().trim_start_matches("./").to_string();
                if matches!(clean_name.as_str(), "expout" | "experr") {
                    group.named_outputs.insert(clean_name.clone(), body.clone());
                }
                if has_cobol_ext(&clean_name) {
                    group.cobol_text_upper.push_str(&body.to_uppercase());
                }
                if Path::new(&clean_name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("c"))
                    && body.contains("libcob.h")
                {
                    group.xfail_reason = Some(String::from("uses internal libcob.h C API"));
                }
                let wf = WorkspaceFile {
                    relative_path: clean_name.clone(),
                    contents: body.as_bytes().to_vec(),
                };
                group.known_files.insert(clean_name);
                if group.steps.is_empty() {
                    group.files.push(wf);
                } else {
                    group.steps.push(TestStep::WriteFile(wf));
                }
            }
        }
        "AT_SKIP_IF" => {
            if let Some(pred) = call.args.first() {
                apply_skip_predicate(group, pred);
            }
        }
        "AT_XFAIL_IF" => {
            if let Some(pred) = call.args.first()
                && (pred.trim() == "true" || pred.contains("1 = 1"))
            {
                group.xfail_reason = Some(String::from("AT_XFAIL_IF([true])"));
            }
        }
        "AT_CHECK" => apply_at_check(group, &call.args),
        "RAW_SHELL" => translate_shell_line(
            group,
            call.args.first().map_or("", String::as_str),
            0,
            "",
            "",
        ),
        _ => {}
    }
}

/// Maps `AT_SKIP_IF` shell predicates onto declarative [`Capability`] requirements or `skip_reason`.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `pred` - Shell predicate inside `AT_SKIP_IF([...])`.
pub(super) fn apply_skip_predicate(group: &mut SetupGroupBuilder<'_>, pred: &str) {
    let trimmed = pred.trim();
    if trimmed == "true" {
        group.skip_reason = Some(String::from("AT_SKIP_IF([true])"));
    } else if trimmed.contains("COB_HAS_CURSES") {
        group.capabilities.insert(Capability::CursesPty);
    } else if trimmed.contains("COB_HAS_ISAM") {
        group.capabilities.insert(Capability::Isam);
    } else if trimmed.contains("COB_HAS_XML2") {
        group.capabilities.insert(Capability::Xml);
    } else if trimmed.contains("COB_HAS_JSON") {
        group.capabilities.insert(Capability::Json);
    } else if trimmed.contains("COB_BIGENDIAN") && trimmed.contains(r#"!= "yes""#) {
        group.capabilities.insert(Capability::BigEndian);
    } else if trimmed.contains("COB_HAS_ICONV") {
        group
            .capabilities
            .insert(Capability::IconvCodepage(String::from("UTF-8")));
    }
}

/// Translates an `AT_CHECK([cmd], [status], [stdout], [stderr])` call into declarative [`TestStep`]s.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `args` - Arguments passed to `AT_CHECK`.
pub(super) fn apply_at_check(group: &mut SetupGroupBuilder<'_>, args: &[String]) {
    let Some(cmd_raw) = args.first() else {
        return;
    };
    let exit_str = args.get(1).map_or("0", |s| s.trim());
    let expected_code = exit_str.parse::<i32>().unwrap_or(0);
    let stdout_arg = args.get(2).map_or("", String::as_str);
    let stderr_arg = args.get(3).map_or("", String::as_str);

    let mut joined_lines: Vec<String> = Vec::new();
    let mut pending = String::new();
    for raw_line in cmd_raw.lines() {
        let trimmed = raw_line.trim();
        if pending.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if let Some(prefix) = trimmed.strip_suffix('\\') {
            pending.push_str(prefix);
            pending.push(' ');
        } else {
            pending.push_str(trimmed);
            joined_lines.push(std::mem::take(&mut pending));
        }
    }
    if !pending.trim().is_empty() {
        joined_lines.push(pending);
    }

    for joined in &joined_lines {
        for subcmd in joined.split(';').flat_map(|s| s.split("&&")) {
            let clean = subcmd.trim();
            if !clean.is_empty() {
                translate_shell_line(group, clean, expected_code, stdout_arg, stderr_arg);
            }
        }
    }
}

/// Translates a single non-comment command line inside `AT_CHECK`.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `line` - Trimmed shell command line.
/// * `expected_code` - Expected exit status from `AT_CHECK`.
/// * `stdout_arg` - Expected stdout specification from `AT_CHECK`.
/// * `stderr_arg` - Expected stderr specification from `AT_CHECK`.
pub(super) fn translate_shell_line(
    group: &mut SetupGroupBuilder<'_>,
    line: &str,
    expected_code: i32,
    stdout_arg: &str,
    stderr_arg: &str,
) {
    let (line_env, tokens) = split_env_and_tokens(line);
    let Some(head) = tokens.first().map(String::as_str) else {
        for (k, v) in line_env {
            if let Some(slot) = group.exported_env.iter_mut().find(|(ek, _)| ek == &k) {
                slot.1 = v;
            } else {
                group.exported_env.push((k, v));
            }
        }
        return;
    };
    let mut env_vars = group.exported_env.clone();
    for (k, v) in line_env {
        if let Some(slot) = env_vars.iter_mut().find(|(ek, _)| ek == &k) {
            slot.1 = v;
        } else {
            env_vars.push((k, v));
        }
    }

    if head == "unset" {
        for var_name in tokens.iter().skip(1) {
            group.exported_env.retain(|(k, _)| k != var_name);
        }
        return;
    }
    if matches!(
        head,
        "$COMPILE"
            | "$COMPILE_ONLY"
            | "$COMPILE_MODULE"
            | "$COMPILE_LISTING"
            | "$COMPILE_LISTING0"
            | "$COBC"
    ) {
        if head.starts_with("$COMPILE_LISTING") {
            group.xfail_reason = Some(String::from("cobc print-listing format check"));
        }
        let (eff_code, pipe_stderr) = resolve_pipe_grep_stderr(line, expected_code);
        let eff_stderr = pipe_stderr.as_deref().unwrap_or(stderr_arg);
        if let Some(step) = build_cobc_step(
            group,
            head,
            tokens.get(1..).unwrap_or(&[]),
            env_vars,
            eff_code,
            eff_stderr,
        ) {
            group.steps.push(step);
        }
    } else if matches!(head, "$CC" | "$COMPILE_C") {
        if let Some(step) = build_cc_step(tokens.get(1..).unwrap_or(&[])) {
            group.capabilities.insert(Capability::CCompiler);
            group.steps.push(step);
        }
    } else if matches!(head, "$COBCRUN_DIRECT" | "$COBCRUN" | "$RUN_PROG_MANUAL")
        || head.starts_with("./")
    {
        if tokens.iter().any(|t| t == "&") {
            group.xfail_reason = Some(String::from("cobc CLI / shell environment test"));
            return;
        }
        if head == "$RUN_PROG_MANUAL" {
            group.capabilities.insert(Capability::CursesPty);
        }
        let step = build_run_step(
            group,
            head,
            &tokens,
            env_vars,
            expected_code,
            stdout_arg,
            stderr_arg,
        );
        group.steps.push(step);
    } else if head == "mkdir" {
        apply_mkdir_tokens(group, tokens.get(1..).unwrap_or(&[]));
    } else if head == "sed" {
        apply_sed_template(group, tokens.get(1..).unwrap_or(&[]));
    } else if head == "cat"
        && let Some(target_file) = tokens.get(1)
        && let Some(TestStep::RunBinary(prev_run)) = group.steps.last_mut()
    {
        let matcher = resolve_at_output(stdout_arg, &group.named_outputs);
        prev_run
            .expected_files
            .push((target_file.trim_start_matches("./").to_string(), matcher));
    } else if head == "$DIFF"
        && expected_code == 0
        && let (Some(ref_arg), Some(target_arg)) = (tokens.get(1), tokens.get(2))
    {
        append_diff_file_expectation(group, ref_arg, target_arg);
    }
}

/// Materializes `<dir>/.keep` workspace files for `mkdir [-p] <dir>...` shell commands.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `rest` - Arguments following `mkdir`.
pub(super) fn apply_mkdir_tokens(group: &mut SetupGroupBuilder<'_>, rest: &[String]) {
    for dir_tok in rest.iter().filter(|t| !t.starts_with('-')) {
        let clean_dir = dir_tok.trim_start_matches("./").trim_end_matches('/');
        if !clean_dir.is_empty() {
            let wf = WorkspaceFile {
                relative_path: format!("{clean_dir}/.keep"),
                contents: Vec::new(),
            };
            if group.steps.is_empty() {
                group.files.push(wf);
            } else {
                group.steps.push(TestStep::WriteFile(wf));
            }
        }
    }
}

/// Extracts piped `| $GREP "pattern"` stderr diagnostic expectations from a compiler shell command.
///
/// # Arguments
///
/// * `line` - Raw shell command line.
/// * `expected_code` - Declared exit status from `AT_CHECK`.
#[must_use]
pub(super) fn resolve_pipe_grep_stderr(line: &str, expected_code: i32) -> (i32, Option<String>) {
    if expected_code == 0
        && let Some((_, rhs)) = line.split_once('|')
    {
        let rhs_toks = shell_like_split(rhs.trim());
        if rhs_toks
            .first()
            .is_some_and(|cmd| matches!(cmd.as_str(), "$GREP" | "grep"))
            && let Some(pat) = rhs_toks.iter().skip(1).find(|t| !t.starts_with('-'))
        {
            let eff_code = i32::from(pat.contains(": error:"));
            return (eff_code, Some(pat.clone()));
        }
    }
    (expected_code, None)
}
