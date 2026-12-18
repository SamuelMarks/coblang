//! `ASSIGN TO` path and environment resolver (`DD_<NAME>`, `dd_<name>`, `<NAME>`, `COB_FILE_PATH`,
//! `$VAR` expansion, pipes, concatenated sequential paths, `IO_<NAME>`, and `COB_LS_*` options).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, FileStatusKind, Result};

use crate::status::make_status_code;
use crate::types::{
    ASCII_NUL, ControlCharValidationPolicy, LineSplitPolicy, NullEscapePolicy,
    SequentialAdvancingMode, TabHandlingPolicy, TrailingSpacePolicy,
};

/// ASCII backslash byte (`0x5C`) used to detect Windows-style directory separators in paths.
const ASCII_BACKSLASH: u8 = 0x5C;

/// Read-only environment variable lookup abstraction for deterministic testing and process execution.
pub trait EnvLookup {
    /// Looks up the value of `key` in the active environment, if set.
    ///
    /// # Arguments
    ///
    /// * `key` - Exact environment variable name (case-sensitive on POSIX).
    fn get_var(&self, key: &str) -> Option<String>;
}

/// Host process environment lookup backed by [`std::env::var`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessEnv;

impl EnvLookup for ProcessEnv {
    /// Queries [`std::env::var`] for `key`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable identifier.
    fn get_var(&self, key: &str) -> Option<String> {
        coblang_common::host_env_var(key)
    }
}

/// Deterministic in-memory environment map for unit and conformance tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapEnv {
    /// Stored `(name, value)` environment bindings.
    vars: BTreeMap<String, String>,
}

impl MapEnv {
    /// Creates an empty [`MapEnv`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            vars: BTreeMap::new(),
        }
    }

    /// Builder-style insertion of a `(key, value)` environment variable binding.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    /// * `value` - Environment variable value.
    #[must_use]
    pub fn with_var(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(String::from(key), String::from(value));
        self
    }

    /// Sets or updates an environment variable binding in place.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    /// * `value` - Environment variable value.
    pub fn insert(&mut self, key: &str, value: &str) {
        self.vars.insert(String::from(key), String::from(value));
    }
}

impl EnvLookup for MapEnv {
    /// Looks up `key` inside the in-memory `BTreeMap`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable identifier.
    fn get_var(&self, key: &str) -> Option<String> {
        self.vars.get(key).cloned()
    }
}

/// Standard console/stream device target in `ASSIGN TO DISPLAY | KEYBOARD | SYSERR | ":CI:" | ":CO:" | ":CE:"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StandardDevice {
    /// Standard output (`DISPLAY` / `STDOUT` / `:CO:`).
    DisplayStdout,
    /// Standard input (`KEYBOARD` / `STDIN` / `:CI:`).
    KeyboardStdin,
    /// Standard error (`SYSERR` / `STDERR` / `:CE:`).
    SyserrStderr,
}

/// Direction of a subprocess pipe command in `ASSIGN TO "<cmd" | ">cmd" | "|cmd"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipeDirection {
    /// Read standard output of subprocess (`"<cmd"`, valid for `OPEN INPUT`).
    ReadFromCommand,
    /// Write standard input of subprocess (`">cmd"`, valid for `OPEN OUTPUT` / `OPEN EXTEND`).
    WriteToCommand,
    /// Bidirectional subprocess stdin/stdout pipe (`"|cmd"`, valid for `OPEN I-O` / `INPUT` / `OUTPUT`).
    BidirectionalCommand,
}

/// Controls whether string literals and dynamic paths apply `DD_*` / `$VAR` environment mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiteralEnvPolicy {
    /// Treat filenames strictly as literal paths without `DD_*` or `$VAR` indirection (`-fno-filename-mapping`).
    LiteralOnly,
    /// Apply `DD_<NAME>`, `dd_<name>`, `<NAME>`, and `$VAR` expansion (`-ffilename-mapping`).
    CheckEnvWhenBareName,
}

/// Controls whether mainframe organization prefixes (`S-`, `AS-`, `UT-S-`) are stripped from external names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssignPrefixPolicy {
    /// Preserve the full external name verbatim.
    PreserveFull,
    /// Strip leading mainframe JCL prefixes (`UT-S-`, `AS-`, `S-`) before `DD_*` lookup and fallback filename.
    StripMainframePrefix,
}

/// Dialect configuration governing `ASSIGN TO` resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AssignResolutionConfig {
    /// Environment lookup policy for string literals and dynamic variables.
    pub literal_env_policy: LiteralEnvPolicy,
    /// Mainframe prefix stripping policy for external DD names.
    pub prefix_policy: AssignPrefixPolicy,
}

impl Default for AssignResolutionConfig {
    /// Returns the default `GnuCOBOL` / `gcobol` compatible resolution policy.
    fn default() -> Self {
        Self {
            literal_env_policy: LiteralEnvPolicy::CheckEnvWhenBareName,
            prefix_policy: AssignPrefixPolicy::StripMainframePrefix,
        }
    }
}

/// Source specification of a COBOL `SELECT ... ASSIGN TO` clause at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignSource {
    /// Quoted string literal (`ASSIGN TO "orders.dat"`).
    Literal(String),
    /// External DD/environment identifier (`ASSIGN TO [EXTERNAL] INFILE` or `"S-INFILE"`).
    ExternalName(String),
    /// Dynamic `WORKING-STORAGE` / `LOCAL-STORAGE` / `LINKAGE` alphanumeric field bytes.
    DynamicVariable(Vec<u8>),
    /// Standard stream device (`DISPLAY`, `KEYBOARD`, `SYSERR`).
    Device(StandardDevice),
}

/// Provenance indicating how [`resolve_assign_target`] obtained the final target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssignResolutionOrigin {
    /// Matched `DD_<NAME>` environment variable.
    DdUpperEnv,
    /// Matched `dd_<name>` environment variable.
    DdLowerEnv,
    /// Matched `<NAME>` environment variable.
    DirectEnv,
    /// Extracted from a dynamic `WORKING-STORAGE` data item.
    DynamicVariable,
    /// Taken directly from a string literal path.
    LiteralPath,
    /// Defaulted to the normalized external name when no `DD_*` / `<NAME>` env var was set.
    DefaultExternalFilename,
    /// Bound to a standard stream device (`STDOUT` / `STDIN` / `STDERR`).
    StandardDevice,
    /// Bound to a subprocess command pipe (`<cmd`, `>cmd`, `|cmd`).
    PipeCommand,
}

/// Concrete resolved destination of an `ASSIGN TO` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedAssignTarget {
    /// Concrete filesystem path (with `COB_FILE_PATH` applied when relative).
    FilesystemPath(PathBuf),
    /// Standard process stream device.
    StandardDevice(StandardDevice),
    /// Subprocess pipe command (`<cmd`, `>cmd`, `|cmd`).
    Pipe {
        /// Pipe I/O direction.
        direction: PipeDirection,
        /// Shell command text following the leading `<`, `>`, or `|` marker.
        command: String,
    },
}

/// Complete output of resolving a COBOL `ASSIGN TO` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAssign {
    /// Resolved filesystem path, standard stream device, or pipe command.
    pub target: ResolvedAssignTarget,
    /// Resolution step that produced `target`.
    pub origin: AssignResolutionOrigin,
}

/// Per-file format, advancing, keycheck, trace, and rollback override parsed from `IO_<FILENAME>` or `IX_OPTIONS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct IoFileFormatOverride {
    /// Optional explicit format vendor (`true` = `MF`, `false` = `GC`).
    pub is_mf_format: Option<bool>,
    /// Optional explicit sequential type (`true` = `SA` advancing, `false` = `SQ` plain sequential).
    pub is_advancing_type: Option<bool>,
    /// Optional index key-layout verification override (`true` = enforce, `false` = `keycheck=off`).
    pub keycheck: Option<bool>,
    /// Optional per-file I/O trace override (`true` = `trace`, `false` = `no-trace`).
    pub trace_io: Option<bool>,
    /// Optional transactional rollback buffering override (`true` = `rollback`/`file_log=yes`, `false` = `no-rollback`).
    pub with_rollback: Option<bool>,
}

/// Whether `SELECT ... ASSIGN TO LINE ADVANCING` was declared on a sequential connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancingDeclaration {
    /// No `LINE ADVANCING` clause was declared on `SELECT`.
    Unspecified,
    /// `SELECT ... ASSIGN TO LINE ADVANCING` was declared.
    DeclaredLineAdvancing,
}

impl AdvancingDeclaration {
    /// Returns `true` when `ASSIGN TO LINE ADVANCING` was declared.
    #[must_use]
    pub const fn is_declared(self) -> bool {
        matches!(self, Self::DeclaredLineAdvancing)
    }
}

impl IoFileFormatOverride {
    /// Overlays any `Some(...)` fields from `other` onto `self`.
    ///
    /// # Arguments
    ///
    /// * `other` - Higher-precedence [`IoFileFormatOverride`] to merge.
    pub const fn merge_from(&mut self, other: Self) {
        if other.is_mf_format.is_some() {
            self.is_mf_format = other.is_mf_format;
        }
        if other.is_advancing_type.is_some() {
            self.is_advancing_type = other.is_advancing_type;
        }
        if other.keycheck.is_some() {
            self.keycheck = other.keycheck;
        }
        if other.trace_io.is_some() {
            self.trace_io = other.trace_io;
        }
        if other.with_rollback.is_some() {
            self.with_rollback = other.with_rollback;
        }
    }

    /// Resolves the effective [`SequentialAdvancingMode`] given a compile-time `default_mf` flag
    /// and [`AdvancingDeclaration`].
    ///
    /// # Arguments
    ///
    /// * `default_mf` - `true` when compiled under `-ffile-format=mf` / `-std=mf`.
    /// * `declared_advancing` - Whether `SELECT ... ASSIGN TO LINE ADVANCING` was used.
    #[must_use]
    pub const fn resolve_advancing_mode(
        self,
        default_mf: bool,
        declared_advancing: AdvancingDeclaration,
    ) -> SequentialAdvancingMode {
        let is_mf = match self.is_mf_format {
            Some(v) => v,
            None => default_mf,
        };
        let is_sa = match self.is_advancing_type {
            Some(v) => v,
            None => declared_advancing.is_declared() || is_mf,
        };
        match (is_mf, is_sa) {
            (true, true) => SequentialAdvancingMode::CarriageControlBytes,
            (true, false) | (false, true) => SequentialAdvancingMode::ZeroFilledAdvancingRecords,
            (false, false) => SequentialAdvancingMode::IgnoreAdvancing,
        }
    }
}

/// Parses a raw `IO_<NAME>` or `IX_OPTIONS` option string (`format=MF,type=SA,keycheck=off,trace,...`).
///
/// # Arguments
///
/// * `val` - Raw comma/space/semicolon-separated option string.
#[must_use]
pub fn parse_io_file_override_str(val: &str) -> IoFileFormatOverride {
    let mut out = IoFileFormatOverride::default();
    for part in val.split([',', ' ', ';']) {
        let tok = part.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some((k, v)) = tok.split_once('=') {
            let ku = k.trim().to_ascii_uppercase();
            let vu = v.trim().to_ascii_uppercase();
            apply_kv_io_override(&mut out, &ku, &vu);
        } else {
            let tu = tok.to_ascii_uppercase();
            apply_flag_io_override(&mut out, &tu);
        }
    }
    out
}

/// Applies a single `KEY=VALUE` pair (already uppercased) onto `out`.
///
/// # Arguments
///
/// * `out` - Target override accumulator.
/// * `ku` - Uppercased option key.
/// * `vu` - Uppercased option value.
fn apply_kv_io_override(out: &mut IoFileFormatOverride, ku: &str, vu: &str) {
    match ku {
        "FORMAT" => {
            if vu == "MF" {
                out.is_mf_format = Some(true);
            } else if vu == "GC" {
                out.is_mf_format = Some(false);
            }
        }
        "TYPE" => {
            if vu == "SA" {
                out.is_advancing_type = Some(true);
            } else if vu == "SQ" {
                out.is_advancing_type = Some(false);
            }
        }
        "KEYCHECK" => {
            out.keycheck = parse_override_bool(vu);
        }
        "TRACE" => {
            out.trace_io = parse_override_bool(vu);
        }
        "ROLLBACK" | "WITH_ROLLBACK" | "WITH-ROLLBACK" | "FILE_LOG" => {
            out.with_rollback = parse_override_bool(vu);
        }
        _ => {}
    }
}

/// Applies a bare flag token (`TRACE`, `NO-TRACE`, `KEYCHECK`, `NO-KEYCHECK`, `ROLLBACK`, `NO-ROLLBACK`) onto `out`.
///
/// # Arguments
///
/// * `out` - Target override accumulator.
/// * `tu` - Uppercased flag token.
fn apply_flag_io_override(out: &mut IoFileFormatOverride, tu: &str) {
    match tu {
        "TRACE" => out.trace_io = Some(true),
        "NO-TRACE" | "NOTRACE" | "NO_TRACE" => out.trace_io = Some(false),
        "KEYCHECK" => out.keycheck = Some(true),
        "NO-KEYCHECK" | "NOKEYCHECK" | "NO_KEYCHECK" => out.keycheck = Some(false),
        "ROLLBACK" | "WITH-ROLLBACK" | "WITH_ROLLBACK" => out.with_rollback = Some(true),
        "NO-ROLLBACK" | "NOROLLBACK" | "NO_ROLLBACK" => out.with_rollback = Some(false),
        _ => {}
    }
}

/// Parses an uppercased boolean token (`1`/`Y`/`YES`/`ON`/`TRUE` vs `0`/`N`/`NO`/`OFF`/`FALSE`).
///
/// # Arguments
///
/// * `vu` - Uppercased value token.
#[must_use]
fn parse_override_bool(vu: &str) -> Option<bool> {
    match vu {
        "1" | "Y" | "YES" | "ON" | "TRUE" => Some(true),
        "0" | "N" | "NO" | "OFF" | "FALSE" => Some(false),
        _ => None,
    }
}

/// Parses `IO_<NAME>` (probing `IO_<exact>`, `IO_<UPPER>`, `io_<lower>`) from `env`.
///
/// # Arguments
///
/// * `file_stem` - Logical or physical file identifier (e.g. `"FILEO"`).
/// * `env` - Environment lookup provider.
#[must_use]
pub fn parse_io_file_override(file_stem: &str, env: &dyn EnvLookup) -> IoFileFormatOverride {
    let sanitized = sanitize_env_stem(trim_cobol_path_str(file_stem));
    let upper = sanitized.to_ascii_uppercase();
    let lower = sanitized.to_ascii_lowercase();
    let raw = env
        .get_var(&format!("IO_{sanitized}"))
        .or_else(|| env.get_var(&format!("IO_{upper}")))
        .or_else(|| env.get_var(&format!("io_{lower}")));
    raw.map_or_else(IoFileFormatOverride::default, |val| {
        parse_io_file_override_str(&val)
    })
}

/// Splits `raw_path` into component file paths when `COB_SEQ_CONCAT_NAME` is enabled and the
/// active separator (`COB_SEQ_CONCAT_SEP`, defaulting to `'+'`) occurs inside `raw_path`.
///
/// # Arguments
///
/// * `raw_path` - Resolved or raw sequential filename string.
/// * `env` - Environment lookup provider.
#[must_use]
pub fn split_concatenated_paths(raw_path: &str, env: &dyn EnvLookup) -> Option<Vec<String>> {
    if !env_flag_enabled(env, "COB_SEQ_CONCAT_NAME") {
        return None;
    }
    let sep = env
        .get_var("COB_SEQ_CONCAT_SEP")
        .and_then(|s| s.chars().next())
        .unwrap_or('+');
    if !raw_path.contains(sep) {
        return None;
    }
    let parts: Vec<String> = raw_path
        .split(sep)
        .map(trim_cobol_path_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    (parts.len() >= 2).then_some(parts)
}

/// Strips leading/trailing ASCII spaces (`0x20`) and NUL (`0x00`) bytes from raw path text.
///
/// # Arguments
///
/// * `raw` - Raw string slice from literal, env var, or COBOL data item.
#[must_use]
fn trim_cobol_path_str(raw: &str) -> &str {
    let nul_char = char::from(ASCII_NUL);
    raw.trim_matches(|c: char| c == ' ' || c == nul_char)
}

/// Strips mainframe organization prefixes (`UT-S-`, `AS-`, `S-`) case-insensitively when enabled.
///
/// # Arguments
///
/// * `name` - Trimmed external DD name.
/// * `policy` - Prefix stripping policy.
#[must_use]
fn apply_prefix_policy(name: &str, policy: AssignPrefixPolicy) -> &str {
    match policy {
        AssignPrefixPolicy::PreserveFull => name,
        AssignPrefixPolicy::StripMainframePrefix => {
            let upper = name.to_ascii_uppercase();
            let prefix_len = if upper.starts_with("UT-S-") && name.len() > 5 {
                5
            } else if upper.starts_with("AS-") && name.len() > 3 {
                3
            } else if upper.starts_with("S-") && name.len() > 2 {
                2
            } else {
                0
            };
            name.get(prefix_len..).unwrap_or(name)
        }
    }
}

/// Sanitizes a COBOL identifier for environment lookup by replacing `-` with `_`.
///
/// # Arguments
///
/// * `name` - External DD name.
#[must_use]
fn sanitize_env_stem(name: &str) -> String {
    name.chars()
        .map(|c| if c == '-' { '_' } else { c })
        .collect()
}

/// Probes `DD_<stem>`, `dd_<stem>`, `<stem>` (and case-folded variants) in `env`.
///
/// Exact-case `DD_<stem>`, `dd_<stem>`, `<stem>` are checked in priority order first so
/// lowercase names such as `dot` prefer `DD_dot` over `dd_dot`, followed by uppercase/lowercase
/// COBOL identifier fallbacks (`DD_<UPPER>`, `dd_<lower>`, `<UPPER>`).
///
/// # Arguments
///
/// * `stem` - Identifier or first path segment to look up.
/// * `env` - Environment lookup provider.
#[must_use]
fn lookup_dd_environment(
    stem: &str,
    env: &dyn EnvLookup,
) -> Option<(String, AssignResolutionOrigin)> {
    let sanitized = sanitize_env_stem(stem);
    let upper = sanitized.to_ascii_uppercase();
    let lower = sanitized.to_ascii_lowercase();

    let candidates = [
        (
            format!("DD_{sanitized}"),
            AssignResolutionOrigin::DdUpperEnv,
        ),
        (format!("DD_{upper}"), AssignResolutionOrigin::DdUpperEnv),
        (
            format!("dd_{sanitized}"),
            AssignResolutionOrigin::DdLowerEnv,
        ),
        (format!("dd_{lower}"), AssignResolutionOrigin::DdLowerEnv),
        (sanitized, AssignResolutionOrigin::DirectEnv),
        (String::from(stem), AssignResolutionOrigin::DirectEnv),
        (upper, AssignResolutionOrigin::DirectEnv),
    ];
    for (key, origin) in candidates {
        if let Some(val) = env.get_var(&key) {
            let trimmed = trim_cobol_path_str(&val);
            if !trimmed.is_empty() {
                return Some((String::from(trimmed), origin));
            }
        }
    }
    None
}

/// Splits a `COB_FILE_PATH` value into non-empty directory entries, honoring `;`, `:`, and `${PATHSEP}`
/// without splitting Windows `C:\...` or `C:/...` drive-letter prefixes.
///
/// # Arguments
///
/// * `raw` - Raw `COB_FILE_PATH` environment string.
#[must_use]
pub fn split_cob_file_path_entries(raw: &str) -> Vec<String> {
    let norm = raw.replace("${PATHSEP}", ";").replace("$PATHSEP", ";");
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = norm.chars().peekable();
    while let Some(ch) = chars.next() {
        let is_drive_colon = ch == ':'
            && cur.len() == 1
            && cur.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && chars
                .peek()
                .is_some_and(|&next_ch| next_ch == '/' || next_ch == '\\');
        if ch == ';' || (ch == ':' && !is_drive_colon) {
            let trimmed = trim_cobol_path_str(&cur);
            if !trimmed.is_empty() {
                out.push(String::from(trimmed));
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let trimmed = trim_cobol_path_str(&cur);
    if !trimmed.is_empty() {
        out.push(String::from(trimmed));
    }
    out
}

/// Returns `true` when `raw_path` names the POSIX `"/dev/null"` or Windows `"NUL"` / `"\\\\.\\NUL"` sink device.
///
/// # Arguments
///
/// * `raw_path` - Trimmed path candidate.
#[must_use]
pub fn is_null_device_path(raw_path: &str) -> bool {
    raw_path == "/dev/null"
        || raw_path.eq_ignore_ascii_case("NUL")
        || raw_path.eq_ignore_ascii_case(r"\\.\NUL")
}

/// Applies `COB_FILE_PATH` base-directory prepending when `raw_path` is a relative unanchored
/// filename or subdirectory path (not starting with `/`, `\`, `.`, `:`, pipe, `NUL`, or drive letter).
///
/// # Arguments
///
/// * `raw_path` - Non-empty resolved filename or path string.
/// * `env` - Environment lookup provider queried for `COB_FILE_PATH`.
#[must_use]
fn apply_cob_file_path(raw_path: &str, env: &dyn EnvLookup) -> PathBuf {
    let candidate = Path::new(raw_path);
    if candidate.is_absolute() || starts_with_explicit_anchor(raw_path) {
        return PathBuf::from(candidate);
    }
    if let Some(base) = env.get_var("COB_FILE_PATH")
        && let Some(first_dir) = split_cob_file_path_entries(&base).into_iter().next()
    {
        return Path::new(&first_dir).join(candidate);
    }
    PathBuf::from(candidate)
}

/// Resolves an unanchored relative `raw_path` against colon-separated `COB_FILE_PATH` directories,
///
/// preferring the first directory containing an existing file when `prefer_existing` is `true` and
/// falling back to the first non-empty directory.
///
/// # Arguments
///
/// * `raw_path` - Candidate filesystem path.
/// * `env` - Environment lookup provider queried for `COB_FILE_PATH`.
/// * `prefer_existing` - When `true`, probes each directory with `exists_fn` before defaulting to the first.
/// * `exists_fn` - Existence predicate invoked on candidate paths.
#[must_use]
pub fn resolve_cob_file_path_with_probe(
    raw_path: &Path,
    env: &dyn EnvLookup,
    prefer_existing: bool,
    exists_fn: impl Fn(&Path) -> bool,
) -> PathBuf {
    resolve_cob_file_path_dyn(raw_path, env, prefer_existing, &exists_fn)
}

/// Non-generic core of [`resolve_cob_file_path_with_probe`].
///
/// # Arguments
///
/// * `raw_path` - Candidate filesystem path.
/// * `env` - Environment lookup provider queried for `COB_FILE_PATH`.
/// * `prefer_existing` - When `true`, probes each directory with `exists_fn` before defaulting to the first.
/// * `exists_fn` - Dynamic existence predicate invoked on candidate paths.
#[must_use]
fn resolve_cob_file_path_dyn(
    raw_path: &Path,
    env: &dyn EnvLookup,
    prefer_existing: bool,
    exists_fn: &dyn Fn(&Path) -> bool,
) -> PathBuf {
    let Some(s) = raw_path.to_str() else {
        return raw_path.to_path_buf();
    };
    if raw_path.is_absolute() || starts_with_explicit_anchor(s) {
        return raw_path.to_path_buf();
    }
    let Some(base) = env.get_var("COB_FILE_PATH") else {
        return raw_path.to_path_buf();
    };
    let mut first_candidate: Option<PathBuf> = None;
    for dir_entry in split_cob_file_path_entries(&base) {
        let joined = Path::new(&dir_entry).join(raw_path);
        if prefer_existing && exists_fn(&joined) {
            return joined;
        }
        if first_candidate.is_none() {
            first_candidate = Some(joined);
        }
    }
    first_candidate.unwrap_or_else(|| raw_path.to_path_buf())
}

/// Checks whether `raw_path` starts with `.`, `/`, `\`, `:`, `<`, `>`, `|`, `NUL`, or `X:` drive prefix.
///
/// # Arguments
///
/// * `raw_path` - Non-empty path candidate.
#[must_use]
fn starts_with_explicit_anchor(raw_path: &str) -> bool {
    if is_null_device_path(raw_path) {
        return true;
    }
    let bytes = raw_path.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if matches!(
        first,
        b'.' | b'/' | ASCII_BACKSLASH | b':' | b'<' | b'>' | b'|'
    ) {
        return true;
    }
    first.is_ascii_alphabetic() && bytes.get(1) == Some(&b':')
}

/// Matches `:CI:`, `:CO:`, and `:CE:` standard stream device tokens (`GnuCOBOL` / `Micro Focus`).
///
/// # Arguments
///
/// * `trimmed` - Trimmed path candidate.
#[must_use]
const fn match_colon_device(trimmed: &str) -> Option<StandardDevice> {
    if trimmed.eq_ignore_ascii_case(":CI:") {
        Some(StandardDevice::KeyboardStdin)
    } else if trimmed.eq_ignore_ascii_case(":CO:") {
        Some(StandardDevice::DisplayStdout)
    } else if trimmed.eq_ignore_ascii_case(":CE:") {
        Some(StandardDevice::SyserrStderr)
    } else {
        None
    }
}

/// Matches leading `<cmd`, `>cmd`, or `|cmd` subprocess pipe specifications.
///
/// # Arguments
///
/// * `trimmed` - Trimmed path candidate.
#[must_use]
fn match_pipe_target(trimmed: &str) -> Option<ResolvedAssignTarget> {
    let (direction, rest) = if let Some(cmd) = trimmed.strip_prefix('<') {
        (PipeDirection::ReadFromCommand, cmd)
    } else if let Some(cmd) = trimmed.strip_prefix('>') {
        (PipeDirection::WriteToCommand, cmd)
    } else {
        let cmd = trimmed.strip_prefix('|')?;
        (PipeDirection::BidirectionalCommand, cmd)
    };
    let command = rest.trim();
    if command.is_empty() {
        None
    } else {
        Some(ResolvedAssignTarget::Pipe {
            direction,
            command: String::from(command),
        })
    }
}

/// Expands `$VAR` and `${VAR}` placeholders inside `raw` using `DD_<VAR>`, `dd_<VAR>`, `<VAR>`
/// in `env`, stripping a redundant leading separator when a leading `$VAR` expands to empty.
///
/// # Arguments
///
/// * `raw` - Input path string potentially containing `$VAR` or `${VAR}` references.
/// * `env` - Environment lookup provider.
#[must_use]
pub fn expand_env_vars_in_path(raw: &str, env: &dyn EnvLookup) -> String {
    if !raw.contains('$') {
        return String::from(raw);
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b != b'$' {
            let ch = raw.get(i..).and_then(|s| s.chars().next()).unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let at_leading_edge = out.is_empty();
        if bytes.get(i + 1) == Some(&b'{')
            && let Some(rel_end) = bytes
                .get(i + 2..)
                .and_then(|s| s.iter().position(|&c| c == b'}'))
        {
            let name = raw.get(i + 2..i + 2 + rel_end).unwrap_or("");
            let next_idx = i + 3 + rel_end;
            let expanded = if name.is_empty() {
                None
            } else {
                lookup_dd_environment(name, env).map(|(v, _)| v)
            };
            if let Some(val) = expanded {
                out.push_str(&val);
                i = next_idx;
            } else if at_leading_edge
                && matches!(bytes.get(next_idx), Some(&b'/' | &ASCII_BACKSLASH))
            {
                i = next_idx + 1;
            } else {
                i = next_idx;
            }
            continue;
        }
        let mut end = i + 1;
        while let Some(&nb) = bytes.get(end) {
            if nb.is_ascii_alphanumeric() || nb == b'_' {
                end += 1;
            } else {
                break;
            }
        }
        if end > i + 1 {
            let name = raw.get(i + 1..end).unwrap_or("");
            if let Some((val, _)) = lookup_dd_environment(name, env) {
                out.push_str(&val);
                i = end;
            } else if at_leading_edge && matches!(bytes.get(end), Some(&b'/' | &ASCII_BACKSLASH)) {
                i = end + 1;
            } else {
                i = end;
            }
        } else {
            out.push('$');
            i += 1;
        }
    }
    out
}

/// Applies `GnuCOBOL` `cob_chk_file_mapping` rules (`$VAR` expansion, first-segment `DD_*`
/// lookup, and `COB_FILE_PATH` base directory) to an arbitrary filename string.
///
/// Suitable for both `SELECT ... ASSIGN` resolution and `CBL_*_FILE` system routines.
///
/// # Arguments
///
/// * `raw_name` - Raw filename string.
/// * `prefix_policy` - Mainframe `S-` / `AS-` / `UT-S-` stripping policy on bare names.
/// * `allow_mapping` - Whether `-ffilename-mapping` is enabled.
/// * `env` - Environment lookup provider.
#[must_use]
pub fn map_cobol_filename(
    raw_name: &str,
    prefix_policy: AssignPrefixPolicy,
    allow_mapping: bool,
    env: &dyn EnvLookup,
) -> (PathBuf, Option<AssignResolutionOrigin>) {
    let trimmed = trim_cobol_path_str(raw_name);
    if !allow_mapping {
        return (apply_cob_file_path(trimmed, env), None);
    }
    if trimmed.starts_with('$') {
        let expanded = expand_env_vars_in_path(trimmed, env);
        return (PathBuf::from(expanded), None);
    }
    if starts_with_explicit_anchor(trimmed) {
        let expanded = expand_env_vars_in_path(trimmed, env);
        return (PathBuf::from(expanded), None);
    }
    let expanded = expand_env_vars_in_path(trimmed, env);
    let sep_pos = expanded
        .bytes()
        .position(|b| b == b'/' || b == ASCII_BACKSLASH);
    if let Some(idx) = sep_pos {
        let first_seg = expanded.get(..idx).unwrap_or("");
        let rest = expanded.get(idx + 1..).unwrap_or("");
        if let Some((mapped_seg, origin)) = lookup_dd_environment(first_seg, env) {
            let joined = if rest.is_empty() {
                PathBuf::from(mapped_seg)
            } else {
                Path::new(&mapped_seg).join(rest)
            };
            return (joined, Some(origin));
        }
        (apply_cob_file_path(&expanded, env), None)
    } else {
        let stem = apply_prefix_policy(&expanded, prefix_policy);
        if let Some((mapped, origin)) = lookup_dd_environment(stem, env) {
            (apply_cob_file_path(&mapped, env), Some(origin))
        } else {
            (apply_cob_file_path(stem, env), None)
        }
    }
}

/// Resolves a COBOL `SELECT ... ASSIGN TO` clause into a concrete path, pipe, or standard device.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL file connector name (for error reporting).
/// * `source` - Runtime `ASSIGN TO` source specification.
/// * `config` - Dialect resolution policy.
/// * `env` - Environment variable lookup provider.
///
/// # Errors
///
/// Returns [`CoblangError::RuntimeFileIo`] (`InconsistentFileName31` for empty/blank dynamic
/// variables, or `PermanentError30` for invalid UTF-8 / empty static clauses).
pub fn resolve_assign_target(
    file_name: &str,
    source: &AssignSource,
    config: AssignResolutionConfig,
    env: &dyn EnvLookup,
) -> Result<ResolvedAssign> {
    let allow_mapping = config.literal_env_policy == LiteralEnvPolicy::CheckEnvWhenBareName;
    match source {
        AssignSource::Device(dev) => Ok(ResolvedAssign {
            target: ResolvedAssignTarget::StandardDevice(*dev),
            origin: AssignResolutionOrigin::StandardDevice,
        }),
        AssignSource::DynamicVariable(bytes) => {
            resolve_dynamic_assign(file_name, bytes, allow_mapping, env)
        }
        AssignSource::ExternalName(raw_ext) => {
            resolve_external_assign(file_name, raw_ext, config, allow_mapping, env)
        }
        AssignSource::Literal(raw_lit) => {
            resolve_literal_assign(file_name, raw_lit, config, allow_mapping, env)
        }
    }
}

/// Resolves [`AssignSource::DynamicVariable`] bytes with NUL-termination, `"31"` empty-name
/// detection, `:CI:`/`:CO:`/`:CE:`, pipes, `$VAR`, and `DD_*` mapping.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL file connector name.
/// * `bytes` - Raw COBOL field bytes.
/// * `allow_mapping` - Whether `-ffilename-mapping` is active.
/// * `env` - Environment lookup provider.
///
/// # Errors
///
/// Returns [`CoblangError::RuntimeFileIo`] (`"31"` when empty/spaces, `"30"` on invalid UTF-8).
fn resolve_dynamic_assign(
    file_name: &str,
    bytes: &[u8],
    allow_mapping: bool,
    env: &dyn EnvLookup,
) -> Result<ResolvedAssign> {
    let pre_nul = bytes
        .iter()
        .position(|&b| b == ASCII_NUL)
        .map_or(bytes, |idx| bytes.get(..idx).unwrap_or(&[]));
    if pre_nul.is_empty() {
        return Err(CoblangError::RuntimeFileIo {
            file_name: String::from(file_name),
            status: make_status_code(*b"31"),
            message: String::new(),
        });
    }
    let raw_str = core::str::from_utf8(pre_nul).map_err(|_err| CoblangError::RuntimeFileIo {
        file_name: String::from(file_name),
        status: FileStatusKind::PermanentError30.code(),
        message: String::from("dynamic ASSIGN TO variable contains invalid UTF-8 path bytes"),
    })?;
    let trimmed = trim_cobol_path_str(raw_str);
    if trimmed.is_empty() {
        return Err(CoblangError::RuntimeFileIo {
            file_name: String::from(file_name),
            status: make_status_code(*b"31"),
            message: String::from(" "),
        });
    }
    if let Some(dev) = match_colon_device(trimmed) {
        return Ok(ResolvedAssign {
            target: ResolvedAssignTarget::StandardDevice(dev),
            origin: AssignResolutionOrigin::StandardDevice,
        });
    }
    if let Some(pipe_target) = match_pipe_target(trimmed) {
        return Ok(ResolvedAssign {
            target: pipe_target,
            origin: AssignResolutionOrigin::PipeCommand,
        });
    }
    let (path, _) = map_cobol_filename(
        trimmed,
        AssignPrefixPolicy::PreserveFull,
        allow_mapping,
        env,
    );
    if path.as_os_str().is_empty() {
        return Err(CoblangError::RuntimeFileIo {
            file_name: String::from(file_name),
            status: make_status_code(*b"31"),
            message: String::new(),
        });
    }
    Ok(ResolvedAssign {
        target: ResolvedAssignTarget::FilesystemPath(path),
        origin: AssignResolutionOrigin::DynamicVariable,
    })
}

/// Resolves [`AssignSource::ExternalName`] with `:CI:`/`:CO:`/`:CE:`, pipes, prefix stripping, and `DD_*` lookup.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL file connector name.
/// * `raw_ext` - Raw external identifier.
/// * `config` - Resolution policy.
/// * `allow_mapping` - Whether `-ffilename-mapping` is active.
/// * `env` - Environment lookup provider.
///
/// # Errors
///
/// Returns [`CoblangError::RuntimeFileIo`] when `raw_ext` trims to empty.
fn resolve_external_assign(
    file_name: &str,
    raw_ext: &str,
    config: AssignResolutionConfig,
    allow_mapping: bool,
    env: &dyn EnvLookup,
) -> Result<ResolvedAssign> {
    let trimmed = trim_cobol_path_str(raw_ext);
    if trimmed.is_empty() {
        return Err(CoblangError::RuntimeFileIo {
            file_name: String::from(file_name),
            status: FileStatusKind::PermanentError30.code(),
            message: String::from("EXTERNAL ASSIGN TO name is empty"),
        });
    }
    if let Some(dev) = match_colon_device(trimmed) {
        return Ok(ResolvedAssign {
            target: ResolvedAssignTarget::StandardDevice(dev),
            origin: AssignResolutionOrigin::StandardDevice,
        });
    }
    if let Some(pipe_target) = match_pipe_target(trimmed) {
        return Ok(ResolvedAssign {
            target: pipe_target,
            origin: AssignResolutionOrigin::PipeCommand,
        });
    }
    let stem = apply_prefix_policy(trimmed, config.prefix_policy);
    let (path, mapped_origin) =
        map_cobol_filename(stem, AssignPrefixPolicy::PreserveFull, allow_mapping, env);
    let origin = mapped_origin.unwrap_or(AssignResolutionOrigin::DefaultExternalFilename);
    Ok(ResolvedAssign {
        target: ResolvedAssignTarget::FilesystemPath(path),
        origin,
    })
}

/// Resolves [`AssignSource::Literal`] with `:CI:`/`:CO:`/`:CE:`, pipes, `DD_*` lookup, and `$VAR` expansion.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL file connector name.
/// * `raw_lit` - Raw string literal.
/// * `config` - Resolution policy.
/// * `allow_mapping` - Whether `-ffilename-mapping` is active.
/// * `env` - Environment lookup provider.
///
/// # Errors
///
/// Returns [`CoblangError::RuntimeFileIo`] when `raw_lit` trims to empty.
fn resolve_literal_assign(
    file_name: &str,
    raw_lit: &str,
    config: AssignResolutionConfig,
    allow_mapping: bool,
    env: &dyn EnvLookup,
) -> Result<ResolvedAssign> {
    let trimmed = trim_cobol_path_str(raw_lit);
    if trimmed.is_empty() {
        return Err(CoblangError::RuntimeFileIo {
            file_name: String::from(file_name),
            status: FileStatusKind::PermanentError30.code(),
            message: String::from("literal ASSIGN TO path is empty"),
        });
    }
    if let Some(dev) = match_colon_device(trimmed) {
        return Ok(ResolvedAssign {
            target: ResolvedAssignTarget::StandardDevice(dev),
            origin: AssignResolutionOrigin::StandardDevice,
        });
    }
    if let Some(pipe_target) = match_pipe_target(trimmed) {
        return Ok(ResolvedAssign {
            target: pipe_target,
            origin: AssignResolutionOrigin::PipeCommand,
        });
    }
    let is_bare = !trimmed.bytes().any(|b| b == b'/' || b == ASCII_BACKSLASH);
    let prefix_pol = if is_bare {
        config.prefix_policy
    } else {
        AssignPrefixPolicy::PreserveFull
    };
    let (path, mapped_origin) = map_cobol_filename(trimmed, prefix_pol, allow_mapping, env);
    let origin = mapped_origin.unwrap_or(AssignResolutionOrigin::LiteralPath);
    Ok(ResolvedAssign {
        target: ResolvedAssignTarget::FilesystemPath(path),
        origin,
    })
}

/// Runtime options for `LINE SEQUENTIAL` parsed from `COB_LS_FIXED`, `COB_LS_NULLS`,
/// `COB_LS_SPLIT`, `COB_LS_INSTAB`, and `COB_LS_VALIDATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineSequentialEnvOptions {
    /// Trailing-space handling derived from `COB_LS_FIXED`.
    pub trailing_spaces: TrailingSpacePolicy,
    /// Control-character NUL escaping derived from `COB_LS_NULLS`.
    pub null_escapes: NullEscapePolicy,
    /// Long-line splitting vs truncation derived from `COB_LS_SPLIT`.
    pub split_policy: LineSplitPolicy,
    /// 8-column tab compression/expansion derived from `COB_LS_INSTAB`.
    pub tab_policy: TabHandlingPolicy,
    /// Control-character validation (`"09"` / `"71"`) derived from `COB_LS_VALIDATE`.
    pub control_validation: ControlCharValidationPolicy,
}

impl LineSequentialEnvOptions {
    /// Parses `COB_LS_FIXED`, `COB_LS_NULLS`, `COB_LS_SPLIT`, `COB_LS_INSTAB`, and `COB_LS_VALIDATE` from `env`.
    ///
    /// Recognized truthy values (case-insensitive): `"1"`, `"Y"`, `"YES"`, `"ON"`, `"TRUE"`.
    ///
    /// # Arguments
    ///
    /// * `env` - Environment lookup provider.
    #[must_use]
    pub fn from_env(env: &dyn EnvLookup) -> Self {
        let trailing_spaces = if env_flag_enabled(env, "COB_LS_FIXED") {
            TrailingSpacePolicy::PreserveFixedSpaces
        } else {
            TrailingSpacePolicy::StripTrailingSpaces
        };
        let null_escapes = if env_flag_enabled(env, "COB_LS_NULLS") {
            NullEscapePolicy::NullPrefixControlBytes
        } else {
            NullEscapePolicy::RawBytes
        };
        let split_policy = if env_flag_disabled(env, "COB_LS_SPLIT") {
            LineSplitPolicy::TruncateWithStatus04
        } else {
            LineSplitPolicy::SplitWithStatus06
        };
        let tab_policy = if env_flag_enabled(env, "COB_LS_INSTAB") {
            TabHandlingPolicy::InsertAndExpandTabs
        } else {
            TabHandlingPolicy::PreserveLiteralBytes
        };
        let control_validation = if env_flag_enabled(env, "COB_LS_VALIDATE") {
            ControlCharValidationPolicy::ValidateControlBytes09And71
        } else {
            ControlCharValidationPolicy::AllowAllBytes
        };
        Self {
            trailing_spaces,
            null_escapes,
            split_policy,
            tab_policy,
            control_validation,
        }
    }
}

/// Evaluates whether an environment flag variable is explicitly set to a falsy COBOL runtime token.
///
/// # Arguments
///
/// * `env` - Environment lookup provider.
/// * `key` - Environment variable name.
#[must_use]
pub fn env_flag_disabled(env: &dyn EnvLookup, key: &str) -> bool {
    let Some(raw) = env.get_var(key) else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_uppercase().as_str(),
        "0" | "N" | "NO" | "OFF" | "FALSE"
    )
}

/// Evaluates whether an environment flag variable is set to a truthy COBOL runtime token.
///
/// # Arguments
///
/// * `env` - Environment lookup provider.
/// * `key` - Environment variable name.
#[must_use]
pub fn env_flag_enabled(env: &dyn EnvLookup, key: &str) -> bool {
    let Some(raw) = env.get_var(key) else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_uppercase().as_str(),
        "1" | "Y" | "YES" | "ON" | "TRUE"
    )
}
