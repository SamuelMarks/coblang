//! Strongly-typed domain newtypes, compiler slot enums, and telemetry records for `coblang-bench`.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::PathBuf;

use coblang_common::{CoblangError, Result, SpeedupRatioCeiling, TargetOsFamily};

/// Maximum permitted `--warmup` count to keep benchmark runs bounded.
pub const MAX_WARMUP_RUNS: u32 = 1_000;

/// Maximum permitted `--runs` sample count per measured command.
pub const MAX_MEASURED_RUNS: u32 = 10_000;

/// Minimum permitted per-subprocess timeout in milliseconds (`50 ms`).
pub const MIN_TIMEOUT_MS: u64 = 50;

/// Maximum permitted per-subprocess timeout in milliseconds (`10 minutes`).
pub const MAX_TIMEOUT_MS: u64 = 600_000;

/// Validated `hyperfine --warmup <N>` run count (`0..=1_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmupCount(u32);

impl WarmupCount {
    /// Default warmup iteration count (`2`).
    pub const DEFAULT: Self = Self(2);

    /// Constructs a validated [`WarmupCount`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Requested warmup run count (`0..=MAX_WARMUP_RUNS`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw > MAX_WARMUP_RUNS`.
    pub fn new(raw: u32) -> Result<Self> {
        if raw > MAX_WARMUP_RUNS {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "WarmupCount",
                value: raw.to_string(),
                reason: format!("warmup count must not exceed {MAX_WARMUP_RUNS}"),
            });
        }
        Ok(Self(raw))
    }

    /// Parses a [`WarmupCount`] from a decimal CLI token.
    ///
    /// # Arguments
    ///
    /// * `raw` - Decimal text representation (e.g. `"2"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] on non-numeric input or [`CoblangError::InvalidDomainValue`] if out of range.
    pub fn parse_str(raw: &str) -> Result<Self> {
        let Ok(parsed) = raw.parse::<u32>() else {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid --warmup count `{raw}`"),
            });
        };
        Self::new(parsed)
    }

    /// Returns the underlying `u32` warmup count.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Validated `hyperfine --runs <N>` sample count (`1..=10_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredRunCount(u32);

impl MeasuredRunCount {
    /// Default timed sample count (`7`).
    pub const DEFAULT: Self = Self(7);

    /// Constructs a validated [`MeasuredRunCount`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Requested timed run count (`1..=MAX_MEASURED_RUNS`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw == 0` or `raw > MAX_MEASURED_RUNS`.
    pub fn new(raw: u32) -> Result<Self> {
        if raw == 0 {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "MeasuredRunCount",
                value: String::from("0"),
                reason: String::from("measured run count must be at least 1"),
            });
        }
        if raw > MAX_MEASURED_RUNS {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "MeasuredRunCount",
                value: raw.to_string(),
                reason: format!("measured run count must not exceed {MAX_MEASURED_RUNS}"),
            });
        }
        Ok(Self(raw))
    }

    /// Parses a [`MeasuredRunCount`] from a decimal CLI token.
    ///
    /// # Arguments
    ///
    /// * `raw` - Decimal text representation (e.g. `"7"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] on non-numeric input or [`CoblangError::InvalidDomainValue`] if out of range.
    pub fn parse_str(raw: &str) -> Result<Self> {
        let Ok(parsed) = raw.parse::<u32>() else {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid --runs count `{raw}`"),
            });
        };
        Self::new(parsed)
    }

    /// Returns the underlying `u32` sample count.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Validated subprocess wall-clock timeout in milliseconds (`50..=600_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BenchmarkTimeoutMs(u64);

impl BenchmarkTimeoutMs {
    /// Ten-second timeout (`10_000 ms`) used for quick `--version` calibration probes.
    pub const TEN_SECONDS: Self = Self(10_000);

    /// Two-minute default timeout (`120_000 ms`) per compilation, parity run, or `hyperfine` step.
    pub const TWO_MINUTES: Self = Self(120_000);

    /// Constructs a validated [`BenchmarkTimeoutMs`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Timeout duration in milliseconds (`MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw < MIN_TIMEOUT_MS` or `raw > MAX_TIMEOUT_MS`.
    pub fn new(raw: u64) -> Result<Self> {
        if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&raw) {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "BenchmarkTimeoutMs",
                value: raw.to_string(),
                reason: format!("timeout must be between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS} ms"),
            });
        }
        Ok(Self(raw))
    }

    /// Parses a [`BenchmarkTimeoutMs`] from a decimal CLI token.
    ///
    /// # Arguments
    ///
    /// * `raw` - Decimal milliseconds text (e.g. `"120000"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] on non-numeric input or [`CoblangError::InvalidDomainValue`] if out of range.
    pub fn parse_str(raw: &str) -> Result<Self> {
        let Ok(parsed) = raw.parse::<u64>() else {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid --timeout-ms value `{raw}`"),
            });
        };
        Self::new(parsed)
    }

    /// Returns the underlying timeout duration in milliseconds.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Scales this single-command timeout across a `hyperfine` batch of `warmup + runs` iterations,
    /// clamping at [`MAX_TIMEOUT_MS`].
    ///
    /// # Arguments
    ///
    /// * `warmup` - Number of `hyperfine --warmup` iterations.
    /// * `runs` - Number of `hyperfine --runs` measured iterations.
    #[must_use]
    pub fn for_hyperfine_batch(self, warmup: WarmupCount, runs: MeasuredRunCount) -> Self {
        let total_runs = u64::from(warmup.get()).saturating_add(u64::from(runs.get()));
        let scaled = self.0.saturating_mul(total_runs);
        Self(if scaled > MAX_TIMEOUT_MS {
            MAX_TIMEOUT_MS
        } else {
            scaled
        })
    }
}

/// Exact non-negative duration in microseconds (`10^-6 s`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Microseconds(u64);

impl Microseconds {
    /// Zero duration (`0 us`).
    pub const ZERO: Self = Self(0);

    /// Wraps a raw microsecond count.
    ///
    /// # Arguments
    ///
    /// * `raw` - Duration in microseconds.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw `u64` microsecond value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Adds `rhs` using saturating 64-bit arithmetic.
    ///
    /// # Arguments
    ///
    /// * `rhs` - Duration to add.
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Formats this duration as milliseconds with two fractional digits (e.g. `"12.35 ms"`).
    #[must_use]
    pub fn format_ms(self) -> String {
        let hundredths = self.0.saturating_add(5) / 10;
        let whole = hundredths / 100;
        let frac = hundredths % 100;
        format!("{whole}.{frac:02} ms")
    }

    /// Formats the relative latency ratio `self / baseline` with two fractional digits (e.g. `"0.78x"`).
    ///
    /// Values `< 1.00x` mean the candidate (`self`) ran faster than `baseline`.
    ///
    /// # Arguments
    ///
    /// * `baseline` - Reference compiler duration.
    #[must_use]
    pub fn format_speed_ratio(self, baseline: Self) -> String {
        let denom = baseline.0.max(1);
        let hundredths = self
            .0
            .saturating_mul(100)
            .saturating_add(denom / 2)
            .checked_div(denom)
            .unwrap_or(0);
        let whole = hundredths / 100;
        let frac = hundredths % 100;
        format!("{whole}.{frac:02}x")
    }

    /// Computes the floating-point latency ratio `self / baseline.max(1 us)` without `as` casts.
    ///
    /// # Arguments
    ///
    /// * `baseline` - Reference compiler duration.
    #[must_use]
    pub fn ratio_over(self, baseline: Self) -> f64 {
        u64_to_f64_lossless_hi_lo(self.0) / u64_to_f64_lossless_hi_lo(baseline.0.max(1))
    }
}

/// Converts a `u64` integer into `f64` via exact 32-bit halves without `as` conversions.
///
/// # Arguments
///
/// * `val` - Unsigned 64-bit integer value.
#[must_use]
fn u64_to_f64_lossless_hi_lo(val: u64) -> f64 {
    let hi = u32::try_from(val >> 32).unwrap_or(0);
    let lo = u32::try_from(val & 0xFFFF_FFFF).unwrap_or(0);
    f64::mul_add(f64::from(hi), 4_294_967_296.0, f64::from(lo))
}

/// Parses a CLI floating-point token into a validated [`SpeedupRatioCeiling`].
///
/// # Arguments
///
/// * `raw` - Raw floating-point CLI value (e.g. `"1.0"`).
/// * `flag` - CLI flag name for diagnostic reporting.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] on syntax failure or [`CoblangError::InvalidDomainValue`] if `<= 0.0` / non-finite.
pub fn parse_ratio_ceiling_str(raw: &str, flag: &str) -> Result<SpeedupRatioCeiling> {
    let Ok(parsed) = raw.parse::<f64>() else {
        return Err(CoblangError::InvalidCli {
            message: format!("invalid `{flag}` floating-point ratio `{raw}`"),
        });
    };
    SpeedupRatioCeiling::try_new(parsed)
}

/// Validated non-negative percentage tolerance (`>= 0.0%`) by which `coblang -O3` may exceed `coblang -O2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct O3SlowdownTolerancePct(
    /// Equivalent `o3 / o2` [`SpeedupRatioCeiling`] (`1.0 + pct / 100.0`).
    SpeedupRatioCeiling,
);

impl O3SlowdownTolerancePct {
    /// Validates `pct >= 0.0` (finite) and converts it into an `o3 / o2` [`SpeedupRatioCeiling`].
    ///
    /// # Arguments
    ///
    /// * `pct` - Maximum permitted percentage slowdown of `-O3` relative to `-O2` (`>= 0.0`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `pct` is `NaN`, infinite, or negative.
    pub fn try_new(pct: f64) -> Result<Self> {
        if !pct.is_finite() || pct < 0.0 {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "O3SlowdownTolerancePct",
                value: pct.to_string(),
                reason: String::from(
                    "-O3 vs -O2 slowdown tolerance percentage must be finite and >= 0.0",
                ),
            });
        }
        let ratio = 1.0 + (pct / 100.0);
        SpeedupRatioCeiling::try_new(ratio).map(Self)
    }

    /// Parses an [`O3SlowdownTolerancePct`] from a CLI percentage token.
    ///
    /// # Arguments
    ///
    /// * `raw` - Floating-point percentage token (e.g. `"5.0"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] on syntax failure or [`CoblangError::InvalidDomainValue`] if `< 0.0` / non-finite.
    pub fn parse_str(raw: &str) -> Result<Self> {
        let Ok(parsed) = raw.parse::<f64>() else {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid --require-o3-not-slower-than-o2-pct percentage `{raw}`"),
            });
        };
        Self::try_new(parsed)
    }

    /// Returns the equivalent `o3 / o2` [`SpeedupRatioCeiling`] (`1.0 + pct / 100.0`).
    #[must_use]
    pub const fn ceiling(self) -> SpeedupRatioCeiling {
        self.0
    }
}

/// Exact non-negative memory or file size in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteSize(u64);

impl ByteSize {
    /// Zero bytes (`0 B`).
    pub const ZERO: Self = Self(0);

    /// Wraps a raw byte count.
    ///
    /// # Arguments
    ///
    /// * `raw` - Size in bytes.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw `u64` byte value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Adds `rhs` using saturating 64-bit arithmetic.
    ///
    /// # Arguments
    ///
    /// * `rhs` - Byte size to add.
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Returns the larger of `self` and `other`.
    ///
    /// # Arguments
    ///
    /// * `other` - Candidate [`ByteSize`] to compare.
    #[must_use]
    pub const fn max_with(self, other: Self) -> Self {
        if self.0 >= other.0 { self } else { other }
    }

    /// Computes `self / count` (clamping `count` to at least `1`).
    ///
    /// # Arguments
    ///
    /// * `count` - Number of items over which to average.
    #[must_use]
    pub fn average_over(self, count: u64) -> Self {
        let denom = count.max(1);
        Self(self.0.checked_div(denom).unwrap_or(0))
    }

    /// Formats this size in mebibytes (`MiB`) rounded to one decimal place (e.g. `"2.5 MiB"`).
    #[must_use]
    pub fn format_mib(self) -> String {
        let tenths = self.0.saturating_mul(10).saturating_add(524_288) / 1_048_576;
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    }

    /// Formats this size in kibibytes (`KiB`) rounded to the nearest whole `KiB` (e.g. `"412 KiB"`).
    #[must_use]
    pub fn format_kib(self) -> String {
        let kib = self.0.saturating_add(512) / 1_024;
        format!("{kib} KiB")
    }

    /// Parses a positive decimal byte ceiling (`>= 1`) from `raw` for CLI flags such as `--max-wasm-oz-bytes`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Decimal byte count string.
    /// * `flag` - CLI flag name for diagnostic reporting.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] on non-numeric input or [`CoblangError::InvalidDomainValue`] if `0`.
    pub fn parse_positive_str(raw: &str, flag: &str) -> Result<Self> {
        let Ok(parsed) = raw.parse::<u64>() else {
            return Err(CoblangError::InvalidCli {
                message: format!("invalid `{flag}` byte size `{raw}`"),
            });
        };
        if parsed == 0 {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "ByteSize",
                value: String::from("0"),
                reason: String::from("byte size ceiling must be >= 1"),
            });
        }
        Ok(Self(parsed))
    }
}

/// Validated non-empty ASCII filename stem (`[A-Za-z0-9_-]+`) identifying a `.cob` benchmark workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadStem(String);

impl WorkloadStem {
    /// Validates and constructs a [`WorkloadStem`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate stem string without file extension.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is empty or contains characters outside `[A-Za-z0-9_-]`.
    pub fn new(raw: &str) -> Result<Self> {
        if raw.is_empty()
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "WorkloadStem",
                value: raw.to_owned(),
                reason: String::from("stem must be non-empty ASCII [A-Za-z0-9_-]+"),
            });
        }
        Ok(Self(raw.to_owned()))
    }

    /// Returns the full validated stem string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the compact table display label (stripping an optional `"bench_"` prefix).
    #[must_use]
    pub fn display_label(&self) -> &str {
        self.0.strip_prefix("bench_").unwrap_or(&self.0)
    }
}

/// Identifies one of the two external GNU COBOL reference compilers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GnuOracleKind {
    /// `GnuCOBOL` (`cobc -x -free -O2`, transpiling COBOL to C + `libcob`).
    Cobc,
    /// `GCC COBOL` (`gcobol -ffree-form -O2`, GCC 15/16+ COBOL frontend + `libgcobol`).
    Gcobol,
}

impl GnuOracleKind {
    /// Returns the default executable name searched on `PATH`.
    #[must_use]
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Cobc => "cobc",
            Self::Gcobol => "gcobol",
        }
    }

    /// Returns the [`coblang_common::BenchmarkToolRole`] corresponding to this GNU COBOL oracle.
    #[must_use]
    pub const fn tool_role(self) -> coblang_common::BenchmarkToolRole {
        match self {
            Self::Cobc => coblang_common::BenchmarkToolRole::Cobc,
            Self::Gcobol => coblang_common::BenchmarkToolRole::Gcobol,
        }
    }

    /// Returns the sandbox output executable filename for this GNU compiler on the active host OS.
    #[must_use]
    pub const fn exe_name(self) -> &'static str {
        self.exe_name_for_os(crate::HOST_OS_FAMILY)
    }

    /// Returns the sandbox output executable filename for `host_os` (`.exe` suffix on Windows).
    ///
    /// # Arguments
    ///
    /// * `host_os` - Target [`TargetOsFamily`].
    #[must_use]
    pub const fn exe_name_for_os(self, host_os: TargetOsFamily) -> &'static str {
        match (self, host_os) {
            (Self::Cobc, TargetOsFamily::Windows) => "cobc_o2_bin.exe",
            (Self::Cobc, _) => "cobc_o2_bin",
            (Self::Gcobol, TargetOsFamily::Windows) => "gcobol_o2_bin.exe",
            (Self::Gcobol, _) => "gcobol_o2_bin",
        }
    }

    /// Returns the `hyperfine --export-json` filename for warm compilation timing.
    #[must_use]
    pub const fn compile_json_name(self) -> &'static str {
        match self {
            Self::Cobc => "compile_cobc_o2.json",
            Self::Gcobol => "compile_gcobol_o2.json",
        }
    }

    /// Returns the `hyperfine --export-json` filename for native execution timing.
    #[must_use]
    pub const fn run_json_name(self) -> &'static str {
        match self {
            Self::Cobc => "run_cobc_o2.json",
            Self::Gcobol => "run_gcobol_o2.json",
        }
    }

    /// Returns the isolated per-compiler subdirectory name inside a workload sandbox.
    #[must_use]
    pub const fn sandbox_subdir_name(self) -> &'static str {
        match self {
            Self::Cobc => "slot_cobc",
            Self::Gcobol => "slot_gcobol",
        }
    }

    /// Returns the ambient environment variable checked when no explicit CLI `--*-bin` flag was passed.
    #[must_use]
    pub const fn override_env_var(self) -> &'static str {
        match self {
            Self::Cobc => "COBC_BIN",
            Self::Gcobol => "GCOBOL_BIN",
        }
    }

    /// Builds the Free-Format `-O2` executable compilation arguments for `staged_cob`.
    ///
    /// # Arguments
    ///
    /// * `staged_cob` - Staged `.cob` source filename inside the workload sandbox.
    #[must_use]
    pub fn compile_args(self, staged_cob: &str) -> Vec<String> {
        match self {
            Self::Cobc => vec![
                String::from("-x"),
                String::from("-free"),
                String::from("-O2"),
                staged_cob.to_owned(),
                String::from("-o"),
                String::from(self.exe_name()),
            ],
            Self::Gcobol => vec![
                String::from("-ffree-form"),
                String::from("-O2"),
                staged_cob.to_owned(),
                String::from("-o"),
                String::from(self.exe_name()),
            ],
        }
    }
}

/// Identifies a `coblang` optimization configuration benchmarked on each workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoblangOptSlot {
    /// Standard release optimization (`coblang -x -free -O2`).
    O2,
    /// Aggressive optimization (`coblang -x -free -O3`).
    O3,
}

impl CoblangOptSlot {
    /// Returns the optimization flag passed to `coblang`.
    #[must_use]
    pub const fn opt_flag(self) -> &'static str {
        match self {
            Self::O2 => "-O2",
            Self::O3 => "-O3",
        }
    }

    /// Returns the sandbox output executable filename for this `coblang` slot on the active host OS.
    #[must_use]
    pub const fn exe_name(self) -> &'static str {
        self.exe_name_for_os(crate::HOST_OS_FAMILY)
    }

    /// Returns the sandbox output executable filename for `host_os` (`.exe` suffix on Windows).
    ///
    /// # Arguments
    ///
    /// * `host_os` - Target [`TargetOsFamily`].
    #[must_use]
    pub const fn exe_name_for_os(self, host_os: TargetOsFamily) -> &'static str {
        match (self, host_os) {
            (Self::O2, TargetOsFamily::Windows) => "coblang_o2_bin.exe",
            (Self::O2, _) => "coblang_o2_bin",
            (Self::O3, TargetOsFamily::Windows) => "coblang_o3_bin.exe",
            (Self::O3, _) => "coblang_o3_bin",
        }
    }

    /// Returns the `hyperfine --export-json` filename for warm compilation timing.
    #[must_use]
    pub const fn compile_json_name(self) -> &'static str {
        match self {
            Self::O2 => "compile_coblang_o2.json",
            Self::O3 => "compile_coblang_o3.json",
        }
    }

    /// Returns the `hyperfine --export-json` filename for native execution timing.
    #[must_use]
    pub const fn run_json_name(self) -> &'static str {
        match self {
            Self::O2 => "run_coblang_o2.json",
            Self::O3 => "run_coblang_o3.json",
        }
    }

    /// Returns the isolated per-slot subdirectory name inside a workload sandbox.
    #[must_use]
    pub const fn sandbox_subdir_name(self) -> &'static str {
        match self {
            Self::O2 => "slot_coblang_o2",
            Self::O3 => "slot_coblang_o3",
        }
    }

    /// Builds the `coblang` Free-Format executable compilation arguments for `staged_cob`.
    ///
    /// # Arguments
    ///
    /// * `staged_cob` - Staged `.cob` source filename inside the workload sandbox.
    #[must_use]
    pub fn compile_args(self, staged_cob: &str) -> Vec<String> {
        vec![
            String::from("-x"),
            String::from("-free"),
            String::from(self.opt_flag()),
            staged_cob.to_owned(),
            String::from("-o"),
            String::from(self.exe_name()),
        ]
    }
}

/// Policy governing whether an external GNU COBOL compiler (`cobc` or `gcobol`) must exist on `PATH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompilerAvailabilityMode {
    /// Probe for the compiler; measure it if installed, or mark its column `N/A` when absent.
    AutoDetect,
    /// Require the compiler to be installed and calibrated, failing with [`CoblangError::BenchmarkToolMissing`] otherwise.
    Required,
    /// Explicitly skip this GNU compiler even if installed on the host.
    Disabled,
}

impl CompilerAvailabilityMode {
    /// Returns the canonical CLI token for this availability mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoDetect => "auto",
            Self::Required => "required",
            Self::Disabled => "disabled",
        }
    }

    /// Parses a [`CompilerAvailabilityMode`] from its CLI token (`auto` | `required` | `disabled`).
    ///
    /// # Arguments
    ///
    /// * `raw` - CLI option token.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is not a recognized mode token.
    pub fn parse_token(raw: &str) -> Result<Self> {
        match raw {
            "auto" => Ok(Self::AutoDetect),
            "required" => Ok(Self::Required),
            "disabled" => Ok(Self::Disabled),
            _ => Err(CoblangError::InvalidCli {
                message: format!(
                    "invalid compiler availability mode `{raw}` (expected auto|required|disabled)"
                ),
            }),
        }
    }
}

/// Policy controlling how `BENCHMARKS.md` is handled after table rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableUpdateMode {
    /// Surgically replace the marker-delimited table in `BENCHMARKS.md` on disk.
    UpdateInPlace,
    /// Render and print the benchmark table without writing to `BENCHMARKS.md`.
    PrintOnly,
    /// Verify that `BENCHMARKS.md` already matches the rendered table byte-for-byte.
    CheckSynchronized,
}

impl TableUpdateMode {
    /// Returns the canonical CLI token for this table update mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpdateInPlace => "in-place",
            Self::PrintOnly => "print-only",
            Self::CheckSynchronized => "check",
        }
    }

    /// Parses a [`TableUpdateMode`] from its CLI token (`in-place` | `print-only` | `check`).
    ///
    /// # Arguments
    ///
    /// * `raw` - CLI option token.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is not a recognized mode token.
    pub fn parse_token(raw: &str) -> Result<Self> {
        match raw {
            "in-place" => Ok(Self::UpdateInPlace),
            "print-only" => Ok(Self::PrintOnly),
            "check" => Ok(Self::CheckSynchronized),
            _ => Err(CoblangError::InvalidCli {
                message: format!(
                    "invalid --update-mode `{raw}` (expected in-place|print-only|check)"
                ),
            }),
        }
    }
}

/// Wall-clock latency distribution and peak resident memory parsed from one `hyperfine` series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleStats {
    /// Median wall-clock time.
    pub median: Microseconds,
    /// Sample standard deviation of wall-clock time.
    pub stddev: Microseconds,
    /// Median peak resident set size (`0 B` when omitted by `hyperfine` 1.x).
    pub peak_rss: ByteSize,
}

/// Complete compilation, execution, RSS, and binary-size metrics for an active compiler slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompilerModeMetrics {
    /// Warm single-file compile + link telemetry.
    pub compile: SampleStats,
    /// Native compiled executable runtime telemetry.
    pub execution: SampleStats,
    /// Linked native executable file size.
    pub binary_size: ByteSize,
}

/// Measured telemetry or unavailability state for a GNU COBOL baseline compiler on one workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OracleSlotState {
    /// Compiler was present, passed stdout parity, and completed `hyperfine` timing.
    Measured(CompilerModeMetrics),
    /// Compiler was absent under `AutoDetect` or skipped via `Disabled`.
    Unavailable {
        /// Short human-readable reason (e.g. `"not installed"` or `"disabled"`).
        reason: String,
    },
}

/// Canonical OS and CPU architecture target recorded in benchmark reports and release tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BenchmarkHostPlatform {
    /// Apple Silicon macOS (`aarch64-apple-darwin`).
    MacOsAarch64,
    /// Intel macOS (`x86_64-apple-darwin`).
    MacOsX86_64,
    /// x86-64 Windows MSVC (`x86_64-pc-windows-msvc`).
    WindowsX86_64,
    /// ARM64 Windows MSVC (`aarch64-pc-windows-msvc`).
    WindowsArm64,
    /// x86-64 GNU/Linux (`x86_64-unknown-linux-gnu`).
    LinuxX86_64,
    /// ARM64 GNU/Linux (`aarch64-unknown-linux-gnu`).
    LinuxAarch64,
    /// WebAssembly WASI Preview 1 under Wasmtime (`wasm32-wasip1`).
    Wasm32Wasip1,
    /// Other host OS or architecture combination.
    Other,
}

impl BenchmarkHostPlatform {
    /// Canonical 5-platform native GitHub Actions benchmark matrix order.
    pub const FIVE_CI_TARGETS: [Self; 5] = [
        Self::MacOsAarch64,
        Self::WindowsX86_64,
        Self::WindowsArm64,
        Self::LinuxX86_64,
        Self::LinuxAarch64,
    ];

    /// Canonical 6-platform (5 native + WebAssembly WASI / Wasmtime) GitHub Actions benchmark matrix order.
    pub const SIX_CI_TARGETS: [Self; 6] = [
        Self::MacOsAarch64,
        Self::WindowsX86_64,
        Self::WindowsArm64,
        Self::LinuxX86_64,
        Self::LinuxAarch64,
        Self::Wasm32Wasip1,
    ];

    /// Maps `(os_name, arch)` (`std::env::consts::OS` + `std::env::consts::ARCH`) to a [`BenchmarkHostPlatform`].
    ///
    /// # Arguments
    ///
    /// * `os_name` - Rust `std::env::consts::OS` identifier (`"macos"`, `"linux"`, `"windows"`, `"wasi"`, etc.).
    /// * `arch` - Rust `std::env::consts::ARCH` identifier (`"aarch64"`, `"x86_64"`, `"wasm32"`, etc.).
    #[must_use]
    pub fn detect(os_name: &str, arch: &str) -> Self {
        match (os_name, arch) {
            ("macos", "aarch64") => Self::MacOsAarch64,
            ("macos", "x86_64") => Self::MacOsX86_64,
            ("windows", "x86_64") => Self::WindowsX86_64,
            ("windows", "aarch64") => Self::WindowsArm64,
            ("linux", "x86_64") => Self::LinuxX86_64,
            ("linux", "aarch64") => Self::LinuxAarch64,
            ("wasi" | "wasm", "wasm32") => Self::Wasm32Wasip1,
            _ => Self::Other,
        }
    }

    /// Detects the active host platform from compile-time OS and architecture constants.
    #[must_use]
    pub fn current_host() -> Self {
        Self::detect(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Returns the canonical CLI / artifact slug for this platform.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::MacOsAarch64 => "macos-aarch64",
            Self::MacOsX86_64 => "macos-x86_64",
            Self::LinuxX86_64 => "linux-x86_64",
            Self::LinuxAarch64 => "linux-aarch64",
            Self::WindowsX86_64 => "windows-x86_64",
            Self::WindowsArm64 => "windows-arm64",
            Self::Wasm32Wasip1 => "wasm32-wasip1",
            Self::Other => "other",
        }
    }

    /// Returns the human-readable platform label used in Markdown tables and release notes.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::MacOsAarch64 => "macOS (aarch64)",
            Self::MacOsX86_64 => "macOS (x86_64)",
            Self::LinuxX86_64 => "Linux (x86_64)",
            Self::LinuxAarch64 => "Linux (aarch64)",
            Self::WindowsX86_64 => "Windows (x86_64)",
            Self::WindowsArm64 => "Windows (ARM64)",
            Self::Wasm32Wasip1 => "WebAssembly (WASI / Wasmtime)",
            Self::Other => "Other Host",
        }
    }

    /// Returns the canonical Rust target triple associated with this platform.
    #[must_use]
    pub const fn target_triple(self) -> &'static str {
        match self {
            Self::MacOsAarch64 => "aarch64-apple-darwin",
            Self::MacOsX86_64 => "x86_64-apple-darwin",
            Self::LinuxX86_64 => "x86_64-unknown-linux-gnu",
            Self::LinuxAarch64 => "aarch64-unknown-linux-gnu",
            Self::WindowsX86_64 => "x86_64-pc-windows-msvc",
            Self::WindowsArm64 => "aarch64-pc-windows-msvc",
            Self::Wasm32Wasip1 => "wasm32-wasip1",
            Self::Other => "unknown-target",
        }
    }

    /// Parses a [`BenchmarkHostPlatform`] from its canonical CLI slug.
    ///
    /// # Arguments
    ///
    /// * `raw` - CLI `--platform` token (e.g. `"macos-aarch64"`, `"windows-x86_64"`, or `"wasm32-wasip1"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is not a recognized platform slug.
    pub fn parse_token(raw: &str) -> Result<Self> {
        match raw {
            "macos-aarch64" => Ok(Self::MacOsAarch64),
            "macos-x86_64" => Ok(Self::MacOsX86_64),
            "linux-x86_64" => Ok(Self::LinuxX86_64),
            "linux-aarch64" => Ok(Self::LinuxAarch64),
            "windows-x86_64" => Ok(Self::WindowsX86_64),
            "windows-arm64" => Ok(Self::WindowsArm64),
            "wasm32-wasip1" => Ok(Self::Wasm32Wasip1),
            "other" => Ok(Self::Other),
            _ => Err(CoblangError::InvalidCli {
                message: format!(
                    "invalid --platform `{raw}` (expected macos-aarch64|macos-x86_64|linux-x86_64|linux-aarch64|windows-x86_64|windows-arm64|wasm32-wasip1|other)"
                ),
            }),
        }
    }
}

/// Accumulates geometric-mean speed ratios (`candidate / baseline`) and win counts (`< 1.00x`).
///
/// Unlike summed wall-clock totals—where a single long-running workload can dominate the suite
/// ratio—the geometric mean assigns equal multiplicative weight to every measured workload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeometricMeanStats {
    /// Number of paired `(candidate, baseline)` workloads recorded.
    sample_count: u64,
    /// Number of workloads where `candidate < baseline` (`< 1.00x`).
    faster_count: u64,
    /// Sum of `ln(max(candidate / baseline, 1e-9))` across recorded pairs.
    sum_ln_ratio: f64,
}

impl GeometricMeanStats {
    /// Empty zero-initialized [`GeometricMeanStats`] accumulator.
    pub const ZERO: Self = Self {
        sample_count: 0,
        faster_count: 0,
        sum_ln_ratio: 0.0,
    };

    /// Incorporates one `(candidate, baseline)` duration pair into the accumulator.
    ///
    /// # Arguments
    ///
    /// * `candidate` - `coblang` (`-O2` or `-O3`) median duration.
    /// * `baseline` - GNU COBOL reference (`cobc` or `gcobol`) median duration.
    pub fn record_pair(&mut self, candidate: Microseconds, baseline: Microseconds) {
        self.sample_count = self.sample_count.saturating_add(1);
        if candidate.as_u64() < baseline.as_u64() {
            self.faster_count = self.faster_count.saturating_add(1);
        }
        let clamped_ratio = candidate.ratio_over(baseline).max(1e-9);
        self.sum_ln_ratio += clamped_ratio.ln();
    }

    /// Returns the number of paired workloads recorded.
    #[must_use]
    pub const fn sample_count(&self) -> u64 {
        self.sample_count
    }

    /// Returns the number of workloads where `candidate` ran strictly faster than `baseline`.
    #[must_use]
    pub const fn faster_count(&self) -> u64 {
        self.faster_count
    }

    /// Computes the geometric mean of recorded `candidate / baseline` ratios, or `None` when empty.
    #[must_use]
    pub fn geomean_ratio(&self) -> Option<f64> {
        if self.sample_count == 0 {
            None
        } else {
            let denom = u64_to_f64_lossless_hi_lo(self.sample_count);
            Some((self.sum_ln_ratio / denom).exp())
        }
    }

    /// Formats `"0.42x [9/12]"` when measured or `"N/A"` when `sample_count == 0`.
    #[must_use]
    pub fn format_geomean_with_wins(&self) -> String {
        self.geomean_ratio().map_or_else(
            || String::from("N/A"),
            |ratio| format!("{ratio:.2}x [{}/{}]", self.faster_count, self.sample_count),
        )
    }

    /// Formats `"0.42x"` when measured or `"N/A"` when `sample_count == 0`.
    #[must_use]
    pub fn format_geomean_only(&self) -> String {
        self.geomean_ratio()
            .map_or_else(|| String::from("N/A"), |ratio| format!("{ratio:.2}x"))
    }
}

/// Complete WebAssembly (`wasm32-wasip1`) JIT, Cranelift `.cwasm` AOT, and `-Oz` `.wasm`/`.wasm.gz` size telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmWorkloadMetrics {
    /// `coblang --target=wasm32-wasip1 -O2` compile + `wasmtime run` JIT execution + `-O2` `.wasm` size.
    pub o2_jit: CompilerModeMetrics,
    /// `coblang --target=wasm32-wasip1 -O3 -msimd128 -mtail-call -flto=thin` compile + `wasmtime run` JIT execution + `-O3` `.wasm` size.
    pub o3_jit: CompilerModeMetrics,
    /// `wasmtime compile` precompiled `.cwasm` Cranelift AOT execution (`wasmtime run --allow-precompiled`).
    pub o3_aot_execution: SampleStats,
    /// Precompiled `.cwasm` Cranelift AOT artifact byte size.
    pub cwasm_aot_bytes: ByteSize,
    /// Minimal `coblang --target=wasm32-wasip1 -Oz -flto` raw `.wasm` binary size.
    pub oz_raw_bytes: ByteSize,
    /// Minimal `coblang --target=wasm32-wasip1 -Oz -flto` RFC 1952 gzip-compressed `.wasm.gz` binary size.
    pub oz_gzip_bytes: ByteSize,
}

/// Complete comparison row for a single `.cob` workload across `cobc`, `gcobol`, `coblang -O2`, `coblang -O3`, and optional WebAssembly telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkWorkloadRow {
    /// Validated workload filename stem.
    pub stem: WorkloadStem,
    /// `GnuCOBOL` (`cobc -x -free -O2`) measurement or unavailability state.
    pub cobc: OracleSlotState,
    /// `GCC COBOL` (`gcobol -ffree-form -O2`) measurement or unavailability state.
    pub gcobol: OracleSlotState,
    /// `coblang -x -free -O2` measurement.
    pub coblang_o2: CompilerModeMetrics,
    /// `coblang -x -free -O3` measurement.
    pub coblang_o3: CompilerModeMetrics,
    /// Optional WebAssembly (`wasm32-wasip1` / Wasmtime) JIT, Cranelift AOT, and `.wasm`/`.wasm.gz` size telemetry.
    pub wasm: Option<WasmWorkloadMetrics>,
}

/// Validated hardware and toolchain provenance recorded alongside a [`BenchmarkSuiteReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerHardwareMetadata {
    /// Host operating system or CI image version string (e.g. `"Ubuntu 24.04"`).
    pub os_version: String,
    /// Host CPU model description (e.g. `"Apple M-series"` or `"AMD EPYC"`).
    pub cpu_model: String,
    /// Logical CPU core count (`>= 1`).
    pub logical_cores: NonZeroU32,
    /// Active LLVM/MLIR major version string (e.g. `"20"`).
    pub llvm_version: String,
    /// Calibrated `hyperfine --version` banner.
    pub hyperfine_version: String,
}

impl RunnerHardwareMetadata {
    /// Validates and constructs [`RunnerHardwareMetadata`].
    ///
    /// # Arguments
    ///
    /// * `os_version` - Non-empty OS or runner image description.
    /// * `cpu_model` - Non-empty CPU model description.
    /// * `logical_cores` - Positive logical CPU count (`>= 1`).
    /// * `llvm_version` - Non-empty LLVM/MLIR version identifier.
    /// * `hyperfine_version` - Non-empty `hyperfine` version identifier.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if any string is blank or `logical_cores == 0`.
    pub fn try_new(
        os_version: &str,
        cpu_model: &str,
        logical_cores: u32,
        llvm_version: &str,
        hyperfine_version: &str,
    ) -> Result<Self> {
        let Some(cores) = NonZeroU32::new(logical_cores) else {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "RunnerHardwareMetadata",
                value: String::from("0"),
                reason: String::from("logical_cores must be >= 1"),
            });
        };
        for (field, raw) in [
            ("os_version", os_version),
            ("cpu_model", cpu_model),
            ("llvm_version", llvm_version),
            ("hyperfine_version", hyperfine_version),
        ] {
            if raw.trim().is_empty() {
                return Err(CoblangError::InvalidDomainValue {
                    domain_type: "RunnerHardwareMetadata",
                    value: raw.to_owned(),
                    reason: format!("{field} must not be empty"),
                });
            }
        }
        Ok(Self {
            os_version: os_version.trim().to_owned(),
            cpu_model: cpu_model.trim().to_owned(),
            logical_cores: cores,
            llvm_version: llvm_version.trim().to_owned(),
            hyperfine_version: hyperfine_version.trim().to_owned(),
        })
    }
}

/// Validated non-empty release tag identifier (e.g. `"v0.0.2"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReleaseTagName(String);

impl ReleaseTagName {
    /// Validates that `raw` is non-empty and free of whitespace or ASCII control characters.
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate release tag string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is empty or contains whitespace/control chars.
    pub fn new(raw: &str) -> Result<Self> {
        if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "ReleaseTagName",
                value: raw.to_owned(),
                reason: String::from(
                    "release tag must be non-empty and free of whitespace or control characters",
                ),
            });
        }
        Ok(Self(raw.to_owned()))
    }

    /// Borrows the validated release tag string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Deduplicated set of [`BenchmarkHostPlatform`] targets required during report aggregation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredPlatformSet(BTreeSet<BenchmarkHostPlatform>);

impl RequiredPlatformSet {
    /// Returns an empty [`RequiredPlatformSet`] imposing no platform-presence constraint.
    #[must_use]
    pub const fn empty() -> Self {
        Self(BTreeSet::new())
    }

    /// Returns the canonical 5-platform native CI target set (`macos-aarch64`, `windows-x86_64`, `windows-arm64`, `linux-x86_64`, `linux-aarch64`).
    #[must_use]
    pub fn five_ci_targets() -> Self {
        Self(BenchmarkHostPlatform::FIVE_CI_TARGETS.into_iter().collect())
    }

    /// Returns the canonical 6-platform CI target set (`all-six`: 5 native targets + `wasm32-wasip1`).
    #[must_use]
    pub fn six_ci_targets() -> Self {
        Self(BenchmarkHostPlatform::SIX_CI_TARGETS.into_iter().collect())
    }

    /// Parses a comma-separated list of platform slugs (or `"all-five"` / `"all-six"` shorthands) into a [`RequiredPlatformSet`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Comma-separated platform slug string (e.g. `"macos-aarch64,linux-x86_64"` or `"all-six"`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is empty or any token is unrecognized.
    pub fn parse_csv(raw: &str) -> Result<Self> {
        if raw == "all-five" {
            return Ok(Self::five_ci_targets());
        }
        if raw == "all-six" {
            return Ok(Self::six_ci_targets());
        }
        if raw.trim().is_empty() {
            return Err(CoblangError::InvalidCli {
                message: String::from("--require-platforms value must not be empty"),
            });
        }
        let mut set = BTreeSet::new();
        for tok in raw.split(',') {
            let platform = BenchmarkHostPlatform::parse_token(tok.trim())?;
            set.insert(platform);
        }
        Ok(Self(set))
    }

    /// Returns `true` when no required platforms were specified.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Borrows the ordered [`BTreeSet`] of required [`BenchmarkHostPlatform`] targets.
    #[must_use]
    pub const fn platforms(&self) -> &BTreeSet<BenchmarkHostPlatform> {
        &self.0
    }
}

/// Strongly-typed configuration for the `coblang-bench merge-reports` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReportsCliArgs {
    /// Input per-platform RFC 8259 JSON report file paths (`>= 1`).
    pub report_paths: Vec<PathBuf>,
    /// Required set of [`BenchmarkHostPlatform`] slugs that must be present without duplicates.
    pub required_platforms: RequiredPlatformSet,
    /// Release tag rendered in the Markdown section header.
    pub tag: ReleaseTagName,
    /// Optional destination path for the rendered GitHub Release Markdown section.
    pub release_markdown_out: Option<PathBuf>,
    /// Optional destination path for `$GITHUB_STEP_SUMMARY` Markdown output.
    pub step_summary_out: Option<PathBuf>,
    /// Optional destination path for the combined multi-platform JSON matrix bundle.
    pub combined_json_out: Option<PathBuf>,
}

/// Final structured report returned by `run_benchmark_suite` or parsed from JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchmarkSuiteReport {
    /// Host OS and CPU architecture target for this benchmark run.
    pub platform: BenchmarkHostPlatform,
    /// Optional runner hardware and toolchain metadata.
    pub hardware: Option<RunnerHardwareMetadata>,
    /// Calibrated `coblang --version` summary banner.
    pub coblang_version: String,
    /// Header label describing the calibrated `cobc` version (or `"N/A"`).
    pub cobc_header: String,
    /// Header label describing the calibrated `gcobol` version (or `"N/A"`).
    pub gcobol_header: String,
    /// Ordered per-workload measurement rows.
    pub rows: Vec<BenchmarkWorkloadRow>,
    /// Rendered GitHub-Flavored Markdown comparison table.
    pub rendered_table: String,
}

/// Workload scale tier selected via `--tier <standard|enterprise>` (`--tier=enterprise`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BenchmarkSuiteTier {
    /// Default differential micro/meso benchmark suite (`benchmarks/suite/*.cob`).
    #[default]
    Standard,
    /// Opt-in enterprise macro-stress suite (`250k`-LOC copybook batch, 4-process `ISAM` WAL, external `SORT` spill).
    Enterprise,
}

impl BenchmarkSuiteTier {
    /// Parses a CLI `--tier` token (`"standard"` or `"enterprise"`, ASCII case-insensitive).
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate CLI token.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidCli`] if `raw` is neither `"standard"` nor `"enterprise"`.
    pub fn parse_token(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("standard") {
            Ok(Self::Standard)
        } else if trimmed.eq_ignore_ascii_case("enterprise") {
            Ok(Self::Enterprise)
        } else {
            Err(CoblangError::InvalidCli {
                message: format!("invalid --tier `{raw}` (expected `standard` or `enterprise`)"),
            })
        }
    }

    /// Returns the canonical lowercase CLI token for this tier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Enterprise => "enterprise",
        }
    }
}
