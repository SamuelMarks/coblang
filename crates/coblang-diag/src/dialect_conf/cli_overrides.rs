//! Cohesive `cli_overrides` submodule for `dialect_conf`.

use super::{
    DialectConfig, INCLUDE_TAB, INCLUDEIF_TAB, PhysicalCancelMode, RuntimeBoolFlag,
    RuntimeBoolFlags, RuntimeConfig, RuntimeConfigKey, RuntimeLoadCase, SQ,
};
use coblang_common::{CoblangError, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Strips `#` comments outside double/single quotes from a `.conf` line.
///
/// # Arguments
///
/// * `line` - Raw `.conf` line.
#[must_use]
pub(super) fn strip_conf_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        if ch == '"' || ch == SQ {
            in_quotes = !in_quotes;
        } else if ch == '#' && !in_quotes {
            return line.get(..idx).unwrap_or(line);
        }
    }
    line
}

/// Builds a [`CoblangError::ConfigLoad`] error for an invalid `key: value` pair.
///
/// # Arguments
///
/// * `path` - Configuration file path.
/// * `line` - 1-based line number.
/// * `key` - Option key.
/// * `val` - Rejected option value.
#[must_use]
pub(super) fn conf_err(path: &str, line: usize, key: &str, val: &str) -> CoblangError {
    CoblangError::ConfigLoad {
        path: std::path::PathBuf::from(path),
        line: coblang_common::LineNumber::from_one_based_clamped(line),
        message: format!("invalid value `{val}` for configuration key `{key}`"),
    }
}

/// Parses a `defaultbyte` / `-fdefaultbyte` value (`none`, `0..=255`, `0x00..=0xFF`, or single ASCII character).
///
/// # Arguments
///
/// * `raw_val` - Trimmed raw configuration value (preserving case and optional quotes).
/// * `lower_val` - Unquoted lowercase configuration value.
/// * `source_path` - Configuration file path for diagnostics.
/// * `line` - 1-based line number for diagnostics.
/// * `key` - Configuration key name for diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::ConfigLoad`] if `raw_val` is not a valid `defaultbyte` specification.
pub(super) fn parse_default_byte_value(
    raw_val: &str,
    lower_val: &str,
    source_path: &str,
    line: usize,
    key: &str,
) -> Result<Option<u8>> {
    let trimmed = raw_val.trim();
    if let Some(unquoted) = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix(SQ).and_then(|s| s.strip_suffix(SQ)))
    {
        if let [single] = unquoted.as_bytes() {
            return Ok(Some(*single));
        }
        return Err(conf_err(source_path, line, key, raw_val));
    }
    match lower_val {
        "none" | "init" => return Ok(None),
        "space" | "spaces" => return Ok(Some(b' ')),
        "zero" | "zeros" | "zeroes" | "low-value" | "low-values" => return Ok(Some(0)),
        "high-value" | "high-values" => return Ok(Some(0xFF)),
        "quote" | "quotes" => return Ok(Some(b'"')),
        _ => {}
    }
    if let Some(hex_str) = lower_val.strip_prefix("0x") {
        let byte = u8::from_str_radix(hex_str, 16)
            .map_err(|_err| conf_err(source_path, line, key, raw_val))?;
        return Ok(Some(byte));
    }
    if let Ok(num) = trimmed.parse::<u8>() {
        return Ok(Some(num));
    }
    if let [single] = trimmed.as_bytes() {
        return Ok(Some(*single));
    }
    Err(conf_err(source_path, line, key, raw_val))
}

impl DialectConfig {
    /// Returns `true` when `word_upper` (already uppercase) is a standard or vendor reserved word in at least one dialect.
    ///
    /// # Arguments
    ///
    /// * `word_upper` - Canonical uppercase identifier token.
    #[must_use]
    pub fn is_reserved_in_any_dialect(word_upper: &str) -> bool {
        crate::standard_words::is_word_in_any_standard_or_vendor_table(word_upper)
    }
}

impl RuntimeBoolFlag {
    /// Returns the bitmask slot `(1 << ordinal)` for this boolean runtime flag.
    #[must_use]
    pub(super) const fn bit(self) -> u16 {
        match self {
            Self::PhysicalCancel => 1 << 0,
            Self::CoreOnError => 1 << 1,
            Self::RedirectDisplay => 1 << 2,
            Self::LsNulls => 1 << 3,
            Self::LsSplit => 1 << 4,
            Self::LsValidate => 1 << 5,
            Self::LsFixed => 1 << 6,
            Self::Sync => 1 << 7,
            Self::UnixLf => 1 << 8,
            Self::DisplayWarn => 1 << 9,
            Self::Legacy => 1 << 10,
            Self::Bell => 1 << 11,
        }
    }
}

impl RuntimeBoolFlags {
    /// Records `flag = enabled` in this bitmask.
    ///
    /// # Arguments
    ///
    /// * `flag` - Target [`RuntimeBoolFlag`].
    /// * `enabled` - Boolean value assigned to `flag`.
    pub const fn set(&mut self, flag: RuntimeBoolFlag, enabled: bool) {
        let mask = flag.bit();
        self.configured_bits |= mask;
        if enabled {
            self.enabled_bits |= mask;
        } else {
            self.enabled_bits &= !mask;
        }
    }

    /// Returns `Some(bool)` if `flag` was explicitly configured in `.cfg`, or `None` otherwise.
    ///
    /// # Arguments
    ///
    /// * `flag` - Target [`RuntimeBoolFlag`].
    #[must_use]
    pub const fn get(self, flag: RuntimeBoolFlag) -> Option<bool> {
        let mask = flag.bit();
        if (self.configured_bits & mask) == 0 {
            None
        } else {
            Some((self.enabled_bits & mask) != 0)
        }
    }
}

impl RuntimeConfigKey {
    /// Parses a raw `.cfg` key (case-insensitive, optional `COB_` prefix, `-` or `_` separators).
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Raw runtime configuration tag name.
    #[must_use]
    pub fn parse_tag(raw_key: &str) -> Option<Self> {
        let lower_key = raw_key.trim().to_ascii_lowercase();
        let canonical = lower_key
            .strip_prefix("cob_")
            .unwrap_or(lower_key.as_str())
            .replace('-', "_");
        match canonical.as_str() {
            "setenv" => Some(Self::SetEnv),
            "unsetenv" => Some(Self::UnsetEnv),
            "physical_cancel" => Some(Self::PhysicalCancel),
            "load_case" => Some(Self::LoadCase),
            "varseq_format" => Some(Self::VarseqFormat),
            "pre_load" => Some(Self::PreLoad),
            "library_path" => Some(Self::LibraryPath),
            "core_on_error" => Some(Self::BoolFlag(RuntimeBoolFlag::CoreOnError)),
            "redirect_display" => Some(Self::BoolFlag(RuntimeBoolFlag::RedirectDisplay)),
            "ls_nulls" => Some(Self::BoolFlag(RuntimeBoolFlag::LsNulls)),
            "ls_split" => Some(Self::BoolFlag(RuntimeBoolFlag::LsSplit)),
            "ls_validate" => Some(Self::BoolFlag(RuntimeBoolFlag::LsValidate)),
            "ls_fixed" => Some(Self::BoolFlag(RuntimeBoolFlag::LsFixed)),
            "sync" => Some(Self::BoolFlag(RuntimeBoolFlag::Sync)),
            "unix_lf" => Some(Self::BoolFlag(RuntimeBoolFlag::UnixLf)),
            "display_warn" => Some(Self::BoolFlag(RuntimeBoolFlag::DisplayWarn)),
            "legacy" => Some(Self::BoolFlag(RuntimeBoolFlag::Legacy)),
            "bell" => Some(Self::BoolFlag(RuntimeBoolFlag::Bell)),
            "sort_chunk" => Some(Self::SortChunk),
            "sort_memory" => Some(Self::SortMemory),
            "dump_width" => Some(Self::DumpWidth),
            "file_path" => Some(Self::FilePath),
            "trace_file" => Some(Self::TraceFile),
            "trace_format" => Some(Self::TraceFormat),
            "core_filename" => Some(Self::CoreFilename),
            "dump_file" => Some(Self::DumpFile),
            "display_print_pipe" => Some(Self::DisplayPrintPipe),
            "display_print_file" => Some(Self::DisplayPrintFile),
            "display_punch_file" => Some(Self::DisplayPunchFile),
            _ => None,
        }
    }
}

impl RuntimeConfig {
    /// Parses and validates a runtime `.cfg` text document, expanding `${VAR:-default}` references
    /// and recursive `include` / `includeif` directives.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.cfg` file text.
    /// * `path` - Logical or physical `.cfg` file path for diagnostics and cycle checks.
    /// * `env_lookup` - Callback resolving ambient environment variable values.
    /// * `include_loader` - Callback loading nested `.cfg` files.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on unknown keys, invalid values, bare `include`,
    /// missing required includes, or recursive include loops.
    pub fn load_cfg_text(
        &mut self,
        text: &str,
        path: &str,
        env_lookup: &dyn Fn(&str) -> Option<String>,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let mut active_stack = BTreeSet::new();
        self.load_cfg_inner(text, path, env_lookup, include_loader, &mut active_stack)
    }

    /// Recursive `.cfg` loader tracking `active_stack` to reject circular includes.
    ///
    /// # Arguments
    ///
    /// * `text` - Raw `.cfg` file text.
    /// * `path` - Active file path.
    /// * `env_lookup` - Environment variable lookup function.
    /// * `include_loader` - Include file loader callback.
    /// * `active_stack` - Currently open `.cfg` file paths.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] on syntax, key/value, or include errors.
    pub(super) fn load_cfg_inner(
        &mut self,
        text: &str,
        path: &str,
        env_lookup: &dyn Fn(&str) -> Option<String>,
        include_loader: &mut dyn FnMut(&str) -> Result<String>,
        active_stack: &mut BTreeSet<String>,
    ) -> Result<()> {
        if !active_stack.insert(String::from(path)) {
            return Err(CoblangError::ConfigLoad {
                path: std::path::PathBuf::from(path),
                line: coblang_common::LineNumber::ONE,
                message: format!("recursive configuration include of `{path}`"),
            });
        }

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = strip_conf_comment(raw_line).trim();
            if trimmed.is_empty() {
                continue;
            }
            if matches!(trimmed, "include" | "includeif") {
                return Err(CoblangError::ConfigLoad {
                    path: std::path::PathBuf::from(path),
                    line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                    message: String::from("'include' without a value!"),
                });
            }
            let inc_parsed = trimmed
                .strip_prefix("includeif ")
                .or_else(|| trimmed.strip_prefix(INCLUDEIF_TAB))
                .map_or_else(
                    || {
                        trimmed
                            .strip_prefix("include ")
                            .or_else(|| trimmed.strip_prefix(INCLUDE_TAB))
                            .map(|r| (false, r.trim()))
                    },
                    |r| Some((true, r.trim())),
                );
            if let Some((optional, raw_target)) = inc_parsed {
                let unquoted = raw_target.trim_matches('"').trim_matches(SQ);
                let expanded = expand_cfg_env_vars(unquoted, env_lookup, &self.env_overrides);
                if expanded.is_empty() {
                    return Err(CoblangError::ConfigLoad {
                        path: std::path::PathBuf::from(path),
                        line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                        message: String::from("'include' without a value!"),
                    });
                }
                match include_loader(&expanded) {
                    Ok(child_text) => {
                        self.load_cfg_inner(
                            &child_text,
                            &expanded,
                            env_lookup,
                            include_loader,
                            active_stack,
                        )?;
                    }
                    Err(err) => {
                        if !optional {
                            return Err(err);
                        }
                    }
                }
                continue;
            }
            let (raw_key, raw_val) = split_runtime_cfg_entry(trimmed);
            let expanded_val = expand_cfg_env_vars(
                raw_val.trim().trim_matches('"').trim_matches(SQ),
                env_lookup,
                &self.env_overrides,
            );
            self.apply_cfg_key_value(raw_key, &expanded_val, path, line_no)?;
        }

        active_stack.remove(path);
        Ok(())
    }

    /// Validates and applies a single runtime `.cfg` key/value entry.
    ///
    /// # Arguments
    ///
    /// * `raw_key` - Raw runtime key (`physical_cancel`, `COB_LOAD_CASE`, `setenv`, etc.).
    /// * `val` - Environment-expanded value string.
    /// * `path` - `.cfg` source path for diagnostics.
    /// * `line` - 1-based line number.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ConfigLoad`] if `raw_key` is unknown or `val` has an invalid type.
    pub fn apply_cfg_key_value(
        &mut self,
        raw_key: &str,
        val: &str,
        path: &str,
        line: usize,
    ) -> Result<()> {
        let Some(parsed_key) = RuntimeConfigKey::parse_tag(raw_key) else {
            return Err(CoblangError::ConfigLoad {
                path: std::path::PathBuf::from(path),
                line: coblang_common::LineNumber::from_one_based_clamped(line),
                message: format!("unknown configuration tag `{raw_key}`"),
            });
        };
        let lower_val = val.trim().to_ascii_lowercase();

        match parsed_key {
            RuntimeConfigKey::SetEnv => {
                let (ek, ev) = val
                    .split_once('=')
                    .or_else(|| val.split_once(' '))
                    .ok_or_else(|| conf_err(path, line, raw_key, val))?;
                let name = ek.trim();
                if name.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.env_overrides
                    .insert(String::from(name), Some(String::from(ev.trim())));
            }
            RuntimeConfigKey::UnsetEnv => {
                let name = val.trim();
                if name.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.env_overrides.insert(String::from(name), None);
            }
            RuntimeConfigKey::PhysicalCancel => {
                let flag = parse_runtime_bool(&lower_val, path, line, raw_key, val)?;
                self.physical_cancel = if flag {
                    PhysicalCancelMode::PhysicalUnload
                } else {
                    PhysicalCancelMode::LogicalOnly
                };
                self.bool_flags.set(RuntimeBoolFlag::PhysicalCancel, flag);
            }
            RuntimeConfigKey::LoadCase => {
                self.load_case = match lower_val.as_str() {
                    "0" | "none" | "default" => RuntimeLoadCase::Preserve,
                    "1" | "lower" => RuntimeLoadCase::Lower,
                    "2" | "upper" => RuntimeLoadCase::Upper,
                    _ => return Err(conf_err(path, line, raw_key, val)),
                };
            }
            RuntimeConfigKey::VarseqFormat => {
                let fmt = lower_val
                    .parse::<u8>()
                    .map_err(|_err| conf_err(path, line, raw_key, val))?;
                if fmt > 3 {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.varseq_format = fmt;
            }
            RuntimeConfigKey::PreLoad | RuntimeConfigKey::LibraryPath => {
                if val.trim().is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                let items: Vec<String> = val
                    .split(':')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                if parsed_key == RuntimeConfigKey::PreLoad {
                    self.pre_load = items;
                } else {
                    self.library_path = items;
                }
            }
            RuntimeConfigKey::BoolFlag(bflag) => {
                let flag = parse_runtime_bool(&lower_val, path, line, raw_key, val)?;
                self.bool_flags.set(bflag, flag);
            }
            RuntimeConfigKey::SortChunk
            | RuntimeConfigKey::SortMemory
            | RuntimeConfigKey::DumpWidth => {
                let bytes = parse_runtime_size(&lower_val, path, line, raw_key, val)?;
                match parsed_key {
                    RuntimeConfigKey::SortChunk => self.sort_chunk_bytes = Some(bytes),
                    RuntimeConfigKey::SortMemory => self.sort_memory_bytes = Some(bytes),
                    _ => self.dump_width = Some(bytes),
                }
            }
            RuntimeConfigKey::FilePath
            | RuntimeConfigKey::TraceFile
            | RuntimeConfigKey::TraceFormat
            | RuntimeConfigKey::CoreFilename
            | RuntimeConfigKey::DumpFile
            | RuntimeConfigKey::DisplayPrintPipe
            | RuntimeConfigKey::DisplayPrintFile
            | RuntimeConfigKey::DisplayPunchFile => {
                let trimmed_val = val.trim();
                if trimmed_val.is_empty() {
                    return Err(conf_err(path, line, raw_key, val));
                }
                self.assign_string_param(parsed_key, String::from(trimmed_val));
            }
        }
        Ok(())
    }

    /// Stores a validated non-empty string runtime parameter into its strongly-typed field.
    ///
    /// # Arguments
    ///
    /// * `key` - String-valued [`RuntimeConfigKey`].
    /// * `value` - Non-empty trimmed parameter string.
    pub(super) fn assign_string_param(&mut self, key: RuntimeConfigKey, value: String) {
        match key {
            RuntimeConfigKey::FilePath => self.file_path = Some(value),
            RuntimeConfigKey::TraceFile => self.trace_file = Some(value),
            RuntimeConfigKey::TraceFormat => self.trace_format = Some(value),
            RuntimeConfigKey::CoreFilename => self.core_filename = Some(value),
            RuntimeConfigKey::DumpFile => self.dump_file = Some(value),
            RuntimeConfigKey::DisplayPrintPipe => self.display_print_pipe = Some(value),
            RuntimeConfigKey::DisplayPrintFile => self.display_print_file = Some(value),
            _ => self.display_punch_file = Some(value),
        }
    }
}

/// Splits a runtime `.cfg` line into `(key, value)` across `=`, `:`, or whitespace.
///
/// # Arguments
///
/// * `trimmed` - Non-empty trimmed `.cfg` line.
#[must_use]
pub(super) fn split_runtime_cfg_entry(trimmed: &str) -> (&str, &str) {
    let first_sep = trimmed.find(['=', ':', ' ', '\t']);
    let Some(idx) = first_sep else {
        return (trimmed, "");
    };
    let key = trimmed.get(..idx).unwrap_or(trimmed);
    let rest = trimmed.get(idx + 1..).unwrap_or("").trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    (key, rest)
}

/// Expands `${NAME:-default}`, `${NAME:default}`, and `${NAME}` placeholders in `.cfg` values.
///
/// # Arguments
///
/// * `input` - Raw unquoted `.cfg` value or include path.
/// * `env_lookup` - Ambient environment lookup callback.
/// * `overrides` - Prior `setenv` / `unsetenv` mutations inside the `.cfg` session.
#[must_use]
pub(super) fn expand_cfg_env_vars(
    input: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    overrides: &BTreeMap<String, Option<String>>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = input;
    while let Some(start) = cursor.find("${") {
        out.push_str(cursor.get(..start).unwrap_or(""));
        let after_open = cursor.get(start + 2..).unwrap_or("");
        if let Some(end) = after_open.find('}') {
            let expr = after_open.get(..end).unwrap_or("");
            let (var_name, fallback) = if let Some((n, d)) = expr.split_once(":-") {
                (n.trim(), d)
            } else if let Some((n, d)) = expr.split_once(':') {
                (n.trim(), d)
            } else {
                (expr.trim(), "")
            };
            let resolved = match overrides.get(var_name) {
                Some(Some(v)) if !v.is_empty() => Some(v.clone()),
                Some(_) => None,
                None => env_lookup(var_name).filter(|v| !v.is_empty()),
            };
            out.push_str(resolved.as_deref().unwrap_or(fallback));
            cursor = after_open.get(end + 1..).unwrap_or("");
        } else {
            out.push_str("${");
            cursor = after_open;
        }
    }
    out.push_str(cursor);
    out
}

/// Parses a runtime `.cfg` boolean literal (`true`/`yes`/`on`/`1` vs `false`/`no`/`off`/`0`).
///
/// # Arguments
///
/// * `lower_val` - Lowercase value string.
/// * `path` - `.cfg` file path.
/// * `line` - 1-based line number.
/// * `raw_key` - Original key text.
/// * `raw_val` - Original value text.
///
/// # Errors
///
/// Returns [`CoblangError::ConfigLoad`] if `lower_val` is not a recognized boolean token.
pub(super) fn parse_runtime_bool(
    lower_val: &str,
    path: &str,
    line: usize,
    raw_key: &str,
    raw_val: &str,
) -> Result<bool> {
    match lower_val {
        "true" | "yes" | "on" | "1" | "y" => Ok(true),
        "false" | "no" | "off" | "0" | "n" => Ok(false),
        _ => Err(conf_err(path, line, raw_key, raw_val)),
    }
}

/// Parses an integer or `K`/`M`/`G`-suffixed byte count in a runtime `.cfg` file.
///
/// # Arguments
///
/// * `lower_val` - Lowercase value string.
/// * `path` - `.cfg` file path.
/// * `line` - 1-based line number.
/// * `raw_key` - Original key text.
/// * `raw_val` - Original value text.
///
/// # Errors
///
/// Returns [`CoblangError::ConfigLoad`] if `lower_val` is non-numeric or zero.
pub(super) fn parse_runtime_size(
    lower_val: &str,
    path: &str,
    line: usize,
    raw_key: &str,
    raw_val: &str,
) -> Result<u64> {
    let (digits, mult) = lower_val
        .strip_suffix('k')
        .map(|d| (d.trim(), 1024_u64))
        .or_else(|| {
            lower_val
                .strip_suffix('m')
                .map(|d| (d.trim(), 1024_u64 * 1024))
        })
        .or_else(|| {
            lower_val
                .strip_suffix('g')
                .map(|d| (d.trim(), 1024_u64 * 1024 * 1024))
        })
        .unwrap_or((lower_val, 1_u64));
    let base = digits
        .parse::<u64>()
        .map_err(|_err| conf_err(path, line, raw_key, raw_val))?;
    if base == 0 {
        return Err(conf_err(path, line, raw_key, raw_val));
    }
    Ok(base.saturating_mul(mult))
}
