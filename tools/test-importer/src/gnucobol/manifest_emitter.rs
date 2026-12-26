//! Cohesive `manifest_emitter` submodule for `gnucobol`.

use super::{
    GNUCOBOL_PINNED_COMMIT, GNUCOBOL_UPSTREAM_REPO, GnuCobolImportResult, STANDALONE_XFHFCD3_CPY,
    SetupGroupBuilder, extract_cobc_expected_diagnostics, import_autotest_file,
};
use crate::taxonomy::infer_feature_tags;
use coblang_common::{
    Capability, CompilationMode, CompileCSpec, CompileCobolSpec, Dialect, OptimizationLevel,
    OutputMatcher, Provenance, Result, RunBinarySpec, SourceFormat, SuiteId, TestManifest,
    TestStep, TextEncoding, WorkspaceFile,
};
use std::collections::BTreeMap;
use std::path::Path;

/// Materializes a `sed -e 's/PAT/REPL/' "${TEMPLATE}/file.cob" > dest.cob` template step.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `rest` - Arguments following `sed`.
pub(super) fn apply_sed_template(group: &mut SetupGroupBuilder<'_>, rest: &[String]) {
    if let [flag, expr, src_arg, redir, dest_arg] = rest
        && flag == "-e"
        && redir == ">"
        && let Some((pat, repl)) = parse_sed_subst(expr)
    {
        let template_name = src_arg
            .rsplit_once('/')
            .map_or(src_arg.as_str(), |(_, base)| base);
        if let Some(tmpl) = group.templates.get(template_name) {
            let rendered = tmpl.replace(pat, repl);
            let clean_dest = dest_arg.trim_start_matches("./").to_string();
            group.cobol_text_upper.push_str(&rendered.to_uppercase());
            let wf = WorkspaceFile {
                relative_path: clean_dest.clone(),
                contents: rendered.into_bytes(),
            };
            group.known_files.insert(clean_dest);
            if group.steps.is_empty() {
                group.files.push(wf);
            } else {
                group.steps.push(TestStep::WriteFile(wf));
            }
        }
    }
}

/// Parses a `s/PAT/REPL/` `sed` substitution expression.
///
/// # Arguments
///
/// * `expr` - Candidate `sed -e` expression string.
#[must_use]
pub(super) fn parse_sed_subst(expr: &str) -> Option<(&str, &str)> {
    let body = expr.strip_prefix("s/")?;
    let (pat, tail) = body.split_once('/')?;
    let repl = tail.strip_suffix('/')?;
    Some((pat, repl))
}

/// Attaches a `$DIFF ref target` file expectation onto the most recent `RunBinary` step in `group`.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `ref_arg` - Reference filename argument to `$DIFF`.
/// * `target_arg` - Produced output filename argument to `$DIFF`.
pub(super) fn append_diff_file_expectation(
    group: &mut SetupGroupBuilder<'_>,
    ref_arg: &str,
    target_arg: &str,
) {
    let ref_clean = ref_arg.trim_start_matches("./");
    let target_clean = target_arg.trim_start_matches("./").to_string();
    let ref_bytes = group
        .steps
        .iter()
        .rev()
        .find_map(|st| match st {
            TestStep::WriteFile(wf) if wf.relative_path == ref_clean => Some(wf.contents.clone()),
            _ => None,
        })
        .or_else(|| {
            group
                .files
                .iter()
                .find(|wf| wf.relative_path == ref_clean)
                .map(|wf| wf.contents.clone())
        });
    if let Some(expected_bytes) = ref_bytes
        && let Some(prev_run) = group.steps.iter_mut().rev().find_map(|st| match st {
            TestStep::RunBinary(rb) => Some(rb),
            _ => None,
        })
    {
        prev_run.expected_files.push((
            target_clean,
            OutputMatcher::Exact(String::from_utf8_lossy(&expected_bytes).into_owned()),
        ));
    }
}

/// Splits leading `KEY=VAL` environment assignments from command tokens and handles simple quotes.
///
/// # Arguments
///
/// * `line` - Single shell command line.
#[must_use]
pub(super) fn split_env_and_tokens(line: &str) -> (Vec<(String, String)>, Vec<String>) {
    let raw_toks = shell_like_split(line);
    let mut env = Vec::new();
    let mut idx = 0;
    while let Some(raw_tok) = raw_toks.get(idx) {
        let tok = raw_tok.as_str();
        if tok == "export" {
            idx += 1;
            continue;
        }
        if !tok.starts_with('-')
            && !tok.starts_with('$')
            && !tok.starts_with('.')
            && let Some((k, v)) = tok.split_once('=')
            && !k.is_empty()
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            env.push((String::from(k), String::from(v)));
            idx += 1;
            continue;
        }
        break;
    }
    (env, raw_toks.get(idx..).unwrap_or(&[]).to_vec())
}

/// Splits a shell command line into words respecting `'...'` and `"..."` quotes.
///
/// # Arguments
///
/// * `line` - Shell line to split.
#[must_use]
pub fn shell_like_split(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '\u{0027}' || ch == '"' {
            quote = Some(ch);
        } else if ch == ';' || ch == '|' {
            break;
        } else if ch.is_ascii_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Builds a [`TestStep::CompileCobol`] from a `$COMPILE*` / `$COBC` invocation.
///
/// # Arguments
///
/// * `group` - Active group builder (providing `known_files`).
/// * `head` - Compiler macro variable (`"$COMPILE"`, `"$COMPILE_ONLY"`, etc.).
/// * `rest` - Arguments following `head`.
/// * `env` - Environment variables set for this command.
/// * `expected_code` - Expected compiler exit status.
/// * `stderr_arg` - Expected stderr string for diagnostic extraction.
pub(super) fn build_cobc_step(
    group: &mut SetupGroupBuilder<'_>,
    head: &str,
    rest: &[String],
    env: Vec<(String, String)>,
    expected_code: i32,
    stderr_arg: &str,
) -> Option<TestStep> {
    let mut mode = match head {
        "$COMPILE_ONLY" | "$COMPILE_LISTING" | "$COMPILE_LISTING0" => CompilationMode::SyntaxOnly,
        "$COMPILE_MODULE" | "$COBC" => CompilationMode::CompileModule,
        _ => CompilationMode::BuildExecutable,
    };
    let mut format = SourceFormat::Fixed;
    let mut dialect = Dialect::Gnu;
    let mut include_dirs = Vec::new();
    let mut copy_exts = Vec::new();
    let mut raw_flags = Vec::new();
    if matches!(head, "$COMPILE" | "$COMPILE_MODULE") {
        raw_flags.push(String::from("-debug"));
    }
    let mut sources = Vec::new();
    let mut output = String::new();

    let mut i = 0;
    while let Some(raw_tok) = rest.get(i) {
        let tok = raw_tok.as_str();
        match tok {
            "-x" => mode = CompilationMode::BuildExecutable,
            "-m" | "-b" => mode = CompilationMode::CompileModule,
            "-c" => mode = CompilationMode::CompileObject,
            "-E" => mode = CompilationMode::PreprocessOnly,
            "-S" => mode = CompilationMode::EmitAssembly,
            "-fsyntax-only" => mode = CompilationMode::SyntaxOnly,
            "-free" | "--free" | "-F" => format = SourceFormat::Free,
            "-fixed" | "--fixed" => format = SourceFormat::Fixed,
            "-o" => {
                if let Some(v) = rest.get(i + 1) {
                    output = normalize_autotest_artifact_token(v);
                    i += 1;
                }
            }
            "-I" => {
                if let Some(v) = rest.get(i + 1) {
                    include_dirs.push(v.clone());
                    i += 1;
                }
            }
            "-ext" | "-copyext" => {
                if let Some(v) = rest.get(i + 1) {
                    copy_exts.push(String::from(v));
                    i += 1;
                }
            }
            "-std" | "--tlines" | "-tlines" | "-t" | "-T" | "--copy" | "-copy" | "-D" | "-K" => {
                if let Some(v) = rest.get(i + 1) {
                    apply_two_arg_cobc_flag(tok, v, &mut dialect, &mut raw_flags);
                    i += 1;
                }
            }
            "<" | "2>&1" => break,
            _ => classify_cobc_extra_token(
                tok,
                &mut dialect,
                &mut include_dirs,
                &mut copy_exts,
                &mut raw_flags,
                &mut sources,
            ),
        }
        i += 1;
    }

    sources.retain(|s| group.known_files.contains(s));
    if sources.is_empty() {
        group.xfail_reason = Some(String::from("driver CLI or dynamic shell source check"));
        return None;
    }
    finalize_cobc_step_output(group, mode, expected_code, &sources, &mut output);

    let diags = extract_cobc_expected_diagnostics(stderr_arg);
    Some(TestStep::CompileCobol(CompileCobolSpec {
        mode,
        format,
        dialect,
        optimization: OptimizationLevel::O0,
        encoding: TextEncoding::Ascii,
        sources,
        include_dirs,
        copy_exts,
        library_dirs: Vec::new(),
        libraries: Vec::new(),
        raw_flags,
        output,
        expected_success: expected_code == 0,
        expected_diagnostics: diags,
        bogus_patterns: Vec::new(),
        allow_excess_errors: expected_code != 0,
        prune_patterns: Vec::new(),
        env,
    }))
}

/// Derives default `-x` / `-c` output filenames when `-o` was omitted and records produced artifacts in `group.known_files`.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `mode` - Resolved [`CompilationMode`].
/// * `expected_code` - Expected compiler exit status.
/// * `sources` - Filtered input source/object filenames.
/// * `output` - Mutable output filename slot.
pub(super) fn finalize_cobc_step_output(
    group: &mut SetupGroupBuilder<'_>,
    mode: CompilationMode,
    expected_code: i32,
    sources: &[String],
    output: &mut String,
) {
    if output.is_empty()
        && matches!(
            mode,
            CompilationMode::BuildExecutable | CompilationMode::CompileObject
        )
    {
        let first_src = sources.first().map_or("prog.cob", String::as_str);
        let first_stem = Path::new(first_src)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("prog");
        *output = if mode == CompilationMode::CompileObject {
            format!("{first_stem}.o")
        } else {
            String::from(first_stem)
        };
    }
    if expected_code == 0 && !output.is_empty() {
        group.known_files.insert(output.clone());
    }
}

/// Applies two-token `cobc` flags (`-std <val>`, `--tlines <n>`, `-t <path>`, `--copy <book>`).
///
/// # Arguments
///
/// * `flag` - Leading flag token.
/// * `val` - Value token following `flag`.
/// * `dialect` - Mutable dialect configuration.
/// * `raw_flags` - Mutable raw compiler flag list.
pub(super) fn apply_two_arg_cobc_flag(
    flag: &str,
    val: &str,
    dialect: &mut Dialect,
    raw_flags: &mut Vec<String>,
) {
    match flag {
        "-std" => {
            if let Ok(d) = Dialect::from_cli_name(val) {
                *dialect = d;
            }
            if val.to_ascii_lowercase().ends_with("-strict") {
                raw_flags.push(String::from("-fno-relax-syntax-checks"));
            }
            if val.eq_ignore_ascii_case("bs2000-strict") {
                raw_flags.push(String::from("-fcomment-paragraphs=unconformable"));
            }
            if val.eq_ignore_ascii_case("gcos") || val.eq_ignore_ascii_case("gcos-strict") {
                raw_flags.push(String::from("-fformat=cobol85"));
                raw_flags.push(String::from("-fmissing-period=warning"));
                raw_flags.push(String::from("-fcontrol-division=ok"));
            }
        }
        "--tlines" | "-tlines" => raw_flags.push(format!("--tlines={val}")),
        "-t" => raw_flags.push(format!("-t={val}")),
        "-T" => raw_flags.push(format!("-T={val}")),
        "-D" => raw_flags.push(format!("-D{val}")),
        "-K" => raw_flags.push(format!("-K={val}")),
        // Caller matches `"-std" | "--tlines" | "-tlines" | "-t" | "-T" | "--copy" | "-copy" | "-D" | "-K"`.
        _ => raw_flags.push(format!("--copy={val}")),
    }
}

/// Normalizes Autotest `$COB_OBJECT_EXT`, `$COB_MODULE_EXT`, and `$COB_EXE_EXT` suffixes on compiler inputs/outputs.
///
/// # Arguments
///
/// * `raw` - Raw token from an Autotest shell command.
#[must_use]
pub(super) fn normalize_autotest_artifact_token(raw: &str) -> String {
    raw.trim_start_matches("./")
        .replace(".$COB_OBJECT_EXT", ".o")
        .replace(".${COB_OBJECT_EXT}", ".o")
        .replace(".$COB_MODULE_EXT", ".so")
        .replace(".${COB_MODULE_EXT}", ".so")
        .replace("$COB_EXE_EXT", "")
        .replace("${COB_EXE_EXT}", "")
}

/// Classifies attached `-std=...`, `-I...`, `-W*`/`-f*` flags, or positional source filenames.
///
/// # Arguments
///
/// * `tok` - Single token from a `cobc` command line.
/// * `dialect` - Mutable dialect field.
/// * `include_dirs` - Mutable `-I` list.
/// * `copy_exts` - Mutable `-ext` list.
/// * `raw_flags` - Mutable raw compiler flag list.
/// * `sources` - Mutable source filename list.
pub(super) fn classify_cobc_extra_token(
    tok: &str,
    dialect: &mut Dialect,
    include_dirs: &mut Vec<String>,
    copy_exts: &mut Vec<String>,
    raw_flags: &mut Vec<String>,
    sources: &mut Vec<String>,
) {
    if let Some(val) = tok.strip_prefix("-std=") {
        if let Ok(d) = Dialect::from_cli_name(val) {
            *dialect = d;
        }
        if val.to_ascii_lowercase().ends_with("-strict") {
            raw_flags.push(String::from("-fno-relax-syntax-checks"));
        }
        if val.eq_ignore_ascii_case("bs2000-strict") {
            raw_flags.push(String::from("-fcomment-paragraphs=unconformable"));
        }
        if val.eq_ignore_ascii_case("gcos") || val.eq_ignore_ascii_case("gcos-strict") {
            raw_flags.push(String::from("-fformat=cobol85"));
            raw_flags.push(String::from("-fmissing-period=warning"));
            raw_flags.push(String::from("-fcontrol-division=ok"));
        }
    } else if let Some(ext) = tok
        .strip_prefix("-ext=")
        .or_else(|| tok.strip_prefix("-copyext="))
    {
        copy_exts.push(String::from(ext));
    } else if let Some(dir) = tok.strip_prefix("-I") {
        include_dirs.push(String::from(dir));
    } else if tok.starts_with('-') {
        let supported = tok.starts_with("-W")
            || tok.starts_with("-f")
            || tok.starts_with("-D")
            || matches!(tok, "-g" | "-v" | "-q" | "-w" | "-d" | "-debug" | "--debug")
            || tok.starts_with("-conf=")
            || tok.starts_with("-cb_conf=")
            || tok.starts_with("--tlines=")
            || tok.starts_with("-tlines=")
            || tok.starts_with("--copy=");
        if supported
            && (!matches!(tok, "-debug" | "--debug")
                || !raw_flags.iter().any(|f| f == "-debug" || f == "--debug"))
        {
            raw_flags.push(String::from(tok));
        }
    } else {
        sources.push(normalize_autotest_artifact_token(tok));
    }
}

/// Builds a [`TestStep::CompileC`] from a `$CC` / `$COMPILE_C` command line.
///
/// # Arguments
///
/// * `rest` - Tokens following `$CC`.
pub(super) fn build_cc_step(rest: &[String]) -> Option<TestStep> {
    let mut sources = Vec::new();
    let mut shared = false;
    let mut output = String::from("helper.o");
    let mut i = 0;
    while let Some(raw_tok) = rest.get(i) {
        let t = raw_tok.as_str();
        if matches!(t, "-shared" | "-m") {
            shared = true;
        } else if t == "-o" {
            if let Some(v) = rest.get(i + 1) {
                output.clone_from(v);
                i += 1;
            }
        } else if !t.starts_with('-') && Path::new(t).extension().is_some_and(|e| e == "c") {
            sources.push(t.trim_start_matches("./").to_string());
        }
        i += 1;
    }
    if sources.is_empty() {
        return None;
    }
    Some(TestStep::CompileC(CompileCSpec {
        sources,
        shared,
        output,
    }))
}

/// Builds a [`TestStep::RunBinary`] from `$COBCRUN_DIRECT`, `$COBCRUN`, `$RUN_PROG_MANUAL`, or `./prog`.
///
/// # Arguments
///
/// * `group` - Active group builder.
/// * `head` - Leading command token.
/// * `tokens` - Full command tokens.
/// * `env` - Environment variable pairs.
/// * `expected_code` - Expected process exit code.
/// * `stdout_arg` - Expected stdout spec from `AT_CHECK`.
/// * `stderr_arg` - Expected stderr spec from `AT_CHECK`.
pub(super) fn build_run_step(
    group: &SetupGroupBuilder<'_>,
    head: &str,
    tokens: &[String],
    env: Vec<(String, String)>,
    expected_code: i32,
    stdout_arg: &str,
    stderr_arg: &str,
) -> TestStep {
    let mut via_cobcrun = head == "$COBCRUN";
    let start_idx = usize::from(!head.starts_with("./"));
    let mut target = String::from("./prog");
    let mut prog_args = Vec::new();
    let mut stdin_bytes = Vec::new();

    let mut idx = start_idx;
    let mut seen_target = false;
    while let Some(raw_tok) = tokens.get(idx) {
        let tok = raw_tok.as_str();
        if !seen_target && matches!(tok, "$COBCRUN_DIRECT" | "$COBCRUN" | "$RUN_PROG_MANUAL") {
            if tok == "$COBCRUN" {
                via_cobcrun = true;
            }
            idx += 1;
            continue;
        }
        if tok == "<" {
            if let Some(inp_name) = tokens.get(idx + 1) {
                let clean = inp_name.trim_start_matches("./");
                for f in &group.files {
                    if f.relative_path == clean {
                        stdin_bytes.clone_from(&f.contents);
                    }
                }
            }
            break;
        }
        if !seen_target && !tok.starts_with('-') {
            target = if via_cobcrun || tok.starts_with("./") {
                String::from(tok)
            } else {
                format!("./{tok}")
            };
            seen_target = true;
        } else if seen_target {
            prog_args.push(String::from(tok));
        }
        idx += 1;
    }

    TestStep::RunBinary(RunBinarySpec {
        target,
        via_cobcrun,
        args: prog_args,
        stdin: stdin_bytes,
        env,
        expected_exit_code: expected_code,
        stdout: resolve_at_output(stdout_arg, &group.named_outputs),
        stderr: resolve_at_output(stderr_arg, &group.named_outputs),
        expected_files: Vec::new(),
        timeout_ms: 10_000,
    })
}

/// Converts an Autotest `stdout` / `stderr` expectation argument into an [`OutputMatcher`].
///
/// # Arguments
///
/// * `spec` - Raw 3rd or 4th argument of `AT_CHECK`.
/// * `named_outputs` - Contents of `expout` / `experr` defined via `AT_DATA`.
#[must_use]
pub(super) fn resolve_at_output(
    spec: &str,
    named_outputs: &BTreeMap<String, String>,
) -> OutputMatcher {
    let trimmed = spec.trim();
    if matches!(trimmed, "ignore" | "stdout" | "stderr") {
        return OutputMatcher::Ignore;
    }
    if matches!(trimmed, "expout" | "experr") {
        return named_outputs
            .get(trimmed)
            .cloned()
            .map_or(OutputMatcher::Ignore, OutputMatcher::Exact);
    }
    OutputMatcher::Exact(String::from(spec))
}

/// Finalizes a completed [`SetupGroupBuilder`] into a canonical [`TestManifest`].
///
/// # Arguments
///
/// * `group` - Completed `AT_SETUP` builder.
/// * `file_stem` - `.at` filename stem.
/// * `upstream_rel` - Upstream repo-relative file path.
#[must_use]
pub(super) fn finalize_setup_group(
    mut group: SetupGroupBuilder<'_>,
    file_stem: &str,
    upstream_rel: &str,
) -> TestManifest {
    let has_compile = group
        .steps
        .iter()
        .any(|s| matches!(s, TestStep::CompileCobol(_)));
    if !has_compile {
        let cob_files: Vec<String> = group
            .files
            .iter()
            .filter(|f| has_cobol_ext(&f.relative_path))
            .map(|f| f.relative_path.clone())
            .collect();
        let sources = if cob_files.is_empty() {
            group.files.push(WorkspaceFile {
                relative_path: String::from("_driver_stub.cob"),
                contents: "       IDENTIFICATION DIVISION.\u{000a}       PROGRAM-ID. STUB.\u{000a}"
                    .as_bytes()
                    .to_vec(),
            });
            group.xfail_reason = Some(String::from("cobc CLI / shell environment test"));
            vec![String::from("_driver_stub.cob")]
        } else {
            cob_files
        };
        group.steps.insert(
            0,
            TestStep::CompileCobol(CompileCobolSpec {
                mode: CompilationMode::SyntaxOnly,
                format: SourceFormat::Fixed,
                dialect: Dialect::Gnu,
                optimization: OptimizationLevel::O0,
                encoding: TextEncoding::Ascii,
                sources,
                include_dirs: Vec::new(),
                copy_exts: Vec::new(),
                library_dirs: Vec::new(),
                libraries: Vec::new(),
                raw_flags: Vec::new(),
                output: String::from("stub.o"),
                expected_success: true,
                expected_diagnostics: Vec::new(),
                bogus_patterns: Vec::new(),
                allow_excess_errors: false,
                prune_patterns: Vec::new(),
                env: Vec::new(),
            }),
        );
    }

    let primary_mode = group
        .steps
        .iter()
        .find_map(|s| match s {
            TestStep::CompileCobol(c) => Some(c.mode),
            _ => None,
        })
        .unwrap_or(CompilationMode::SyntaxOnly);

    let tags = infer_feature_tags(
        &group.cobol_text_upper,
        primary_mode,
        Dialect::Gnu,
        &TextEncoding::Ascii,
    );

    let slug = sanitize_slug(&group.title);
    let id = format!("gnucobol/{file_stem}/{:04}_{slug}", group.ordinal);

    TestManifest {
        id,
        suite: SuiteId::GnuCobol,
        provenance: Provenance {
            upstream_repo: String::from(GNUCOBOL_UPSTREAM_REPO),
            upstream_commit: String::from(GNUCOBOL_PINNED_COMMIT),
            source_file: String::from(upstream_rel),
            source_line: group.line,
            original_test_name: group.title,
            spdx_license: String::from("GPL-3.0-or-later"),
        },
        files: group.files,
        steps: group.steps,
        torture_optimizations: Vec::new(),
        required_capabilities: group.capabilities.into_iter().collect(),
        xfail_reason: group.xfail_reason,
        skip_reason: group.skip_reason,
        feature_tags: tags,
        equivalent_tests: Vec::new(),
    }
}

/// Checks whether `filename` has a COBOL source extension (`.cob`, `.cbl`, `.COB`, `.CBL`).
///
/// # Arguments
///
/// * `filename` - Relative workspace filename.
#[must_use]
pub(super) fn has_cobol_ext(filename: &str) -> bool {
    Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cob") || e.eq_ignore_ascii_case("cbl"))
}

/// Sanitizes an `AT_SETUP` title into a compact filesystem/ID-safe ASCII slug.
///
/// # Arguments
///
/// * `title` - Human-readable test title.
#[must_use]
pub(super) fn sanitize_slug(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_sep = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !slug.is_empty() {
            slug.push('_');
            prev_sep = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('_') {
        slug.pop();
    }
    if slug.is_empty() {
        String::from("case")
    } else {
        slug
    }
}

/// Imports the entire `GnuCOBOL` `tests/` directory (`38` `.at` files + `3` standalone `.cob` files).
///
/// # Arguments
///
/// * `gnucobol_tests_root` - Path to `.upstream-cache/gnucobol/tests/`.
///
/// # Errors
///
/// Propagates I/O or Autotest parse errors.
pub fn import_gnucobol_tree(gnucobol_tests_root: &Path) -> Result<GnuCobolImportResult> {
    let manual_prelude = std::fs::read_to_string(gnucobol_tests_root.join("testsuite_manual.at"))?;
    let prelude_only: String = manual_prelude
        .lines()
        .filter(|l| !l.trim_start().starts_with("m4_include"))
        .collect::<Vec<_>>()
        .join("\u{000a}");

    let src_dir = gnucobol_tests_root.join("testsuite.src");
    let mut at_files = Vec::new();
    let mut cob_files = Vec::new();
    for entry in
        std::fs::read_dir(&src_dir).and_then(Iterator::collect::<std::io::Result<Vec<_>>>)?
    {
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "at") {
            at_files.push(p);
        } else if p.extension().is_some_and(|e| e == "cob") {
            cob_files.push(p);
        }
    }
    at_files.sort();
    cob_files.sort();

    let mut by_file = BTreeMap::new();
    let mut total_tests = 0_usize;

    for at_path in at_files {
        let stem = at_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("suite")
            .to_string();
        let fname = at_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("suite.at");
        let rel = format!("tests/testsuite.src/{fname}");
        let prelude = if stem == "run_manual_screen" {
            prelude_only.as_str()
        } else {
            ""
        };
        let list = import_autotest_file(&at_path, &stem, &rel, prelude)?;
        total_tests += list.len();
        by_file.insert(stem, list);
    }

    let standalone = import_standalone_cob_files(&cob_files)?;
    total_tests += standalone.len();
    by_file.insert(String::from("standalone_cob"), standalone);

    Ok(GnuCobolImportResult {
        by_file,
        total_tests,
    })
}

/// Imports standalone `.cob` programs in `tests/testsuite.src/` (`numeric-display.cob`, `numeric-dump.cob`, `tutorial.cob`).
///
/// # Arguments
///
/// * `cob_files` - Sorted paths to standalone `.cob` files.
///
/// # Errors
///
/// Propagates file read errors.
pub(super) fn import_standalone_cob_files(
    cob_files: &[std::path::PathBuf],
) -> Result<Vec<TestManifest>> {
    let mut list = Vec::with_capacity(cob_files.len());
    for path in cob_files {
        let raw_text = std::fs::read_to_string(path)?;
        let instantiated = raw_text.replace("@USAGE@", "USAGE DISPLAY");
        let upper = instantiated.to_uppercase();
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("prog.cob")
            .to_string();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("prog")
            .to_string();
        let tags = infer_feature_tags(
            &upper,
            CompilationMode::BuildExecutable,
            Dialect::Gnu,
            &TextEncoding::Ascii,
        );
        let mut files = vec![WorkspaceFile {
            relative_path: fname.clone(),
            contents: instantiated.into_bytes(),
        }];
        let mut steps = Vec::new();
        let mut cob_sources = vec![fname.clone()];
        let mut caps = Vec::new();
        attach_standalone_companions(&stem, &mut files, &mut steps, &mut cob_sources, &mut caps);
        steps.push(TestStep::CompileCobol(CompileCobolSpec {
            mode: CompilationMode::BuildExecutable,
            format: SourceFormat::Fixed,
            dialect: Dialect::Gnu,
            optimization: OptimizationLevel::O0,
            encoding: TextEncoding::Ascii,
            sources: cob_sources,
            include_dirs: Vec::new(),
            copy_exts: Vec::new(),
            library_dirs: Vec::new(),
            libraries: Vec::new(),
            raw_flags: Vec::new(),
            output: String::from("prog.bin"),
            expected_success: true,
            expected_diagnostics: Vec::new(),
            bogus_patterns: Vec::new(),
            allow_excess_errors: false,
            prune_patterns: Vec::new(),
            env: Vec::new(),
        }));
        steps.push(TestStep::RunBinary(RunBinarySpec {
            target: String::from("./prog.bin"),
            via_cobcrun: false,
            args: Vec::new(),
            stdin: Vec::new(),
            env: Vec::new(),
            expected_exit_code: 0,
            stdout: OutputMatcher::Ignore,
            stderr: OutputMatcher::Ignore,
            expected_files: Vec::new(),
            timeout_ms: 10_000,
        }));
        list.push(TestManifest {
            id: format!("gnucobol/standalone/{stem}"),
            suite: SuiteId::GnuCobol,
            provenance: Provenance {
                upstream_repo: String::from(GNUCOBOL_UPSTREAM_REPO),
                upstream_commit: String::from(GNUCOBOL_PINNED_COMMIT),
                source_file: format!("tests/testsuite.src/{fname}"),
                source_line: 1,
                original_test_name: stem,
                spdx_license: String::from("GPL-3.0-or-later"),
            },
            files,
            steps,
            torture_optimizations: Vec::new(),
            required_capabilities: caps,
            xfail_reason: None,
            skip_reason: None,
            feature_tags: tags,
            equivalent_tests: Vec::new(),
        });
    }
    Ok(list)
}

/// Attaches companion C or copybook files needed by standalone template `.cob` programs.
///
/// # Arguments
///
/// * `stem` - Standalone `.cob` filename stem.
/// * `files` - Workspace file vector.
/// * `steps` - Pre-compile step vector.
/// * `cob_sources` - Compiler input path vector.
/// * `caps` - Required host capability vector.
pub(super) fn attach_standalone_companions(
    stem: &str,
    files: &mut Vec<WorkspaceFile>,
    steps: &mut Vec<TestStep>,
    cob_sources: &mut Vec<String>,
    caps: &mut Vec<Capability>,
) {
    if stem == "numeric-dump" {
        files.push(WorkspaceFile {
            relative_path: String::from("dump.c"),
            contents: Vec::from("int dump(const unsigned char *p) { (void)p; return 0; }\u{000a}"),
        });
        steps.push(TestStep::CompileC(CompileCSpec {
            sources: vec![String::from("dump.c")],
            shared: false,
            output: String::from("dump.o"),
        }));
        cob_sources.push(String::from("dump.o"));
        caps.push(Capability::CCompiler);
    } else if stem == "tutorial" {
        files.push(WorkspaceFile {
            relative_path: String::from("xfhfcd3.cpy"),
            contents: Vec::from(STANDALONE_XFHFCD3_CPY),
        });
    }
}
