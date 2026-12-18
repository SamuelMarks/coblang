//! Expectation baseline ratchet, scoreboard summary formatting, and `llvm-lit` bridge.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use coblang_common::{CoblangError, FeatureTag, Result, SuiteId, TestManifest, TestOutcome};

use crate::engine::TestExecutionRecord;

/// Tab character (`0x09`) separating columns in expectation files.
const TAB: char = '\u{0009}';

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Baseline expectation entry mapping a test ID to its expected [`TestOutcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectationEntry {
    /// Expected outcome (`PASS`, `XFAIL`, or `SKIP`).
    pub outcome: TestOutcome,
    /// Short note explaining why `XFAIL` or `SKIP` is expected.
    pub note: String,
}

/// Summary statistics for a group of tests (by suite or by [`FeatureTag`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutcomeCounts {
    /// Total tests in the bucket.
    pub total: usize,
    /// Passing tests (`PASS`).
    pub pass: usize,
    /// Expected failures (`XFAIL`).
    pub xfail: usize,
    /// Unexpected failures (`FAIL`).
    pub fail: usize,
    /// Unexpected passes (`XPASS`).
    pub xpass: usize,
    /// Skipped tests (`SKIP`).
    pub skip: usize,
}

impl OutcomeCounts {
    /// Increments the counter matching `outcome`.
    ///
    /// # Arguments
    ///
    /// * `outcome` - Classified test outcome to record.
    pub const fn record(&mut self, outcome: TestOutcome) {
        self.total += 1;
        match outcome {
            TestOutcome::Pass => self.pass += 1,
            TestOutcome::XFail => self.xfail += 1,
            TestOutcome::Fail => self.fail += 1,
            TestOutcome::XPass => self.xpass += 1,
            TestOutcome::Skip => self.skip += 1,
        }
    }
}

/// Serializes an expectation map into deterministic sorted line-oriented text.
///
/// # Arguments
///
/// * `entries` - Map from canonical test ID to [`ExpectationEntry`].
#[must_use]
pub fn encode_expectations(entries: &BTreeMap<String, ExpectationEntry>) -> String {
    let mut out = format!("# coblang expectation baseline v1{LF}");
    for (id, entry) in entries {
        let clean_note = entry.note.replace([TAB, LF, '\u{000d}'], " ");
        let _ignored = writeln!(out, "{id}{TAB}{}{TAB}{clean_note}", entry.outcome.as_str());
    }
    out
}

/// Builds a fresh baseline expectation map from observed [`TestExecutionRecord`] items.
///
/// # Arguments
///
/// * `records` - Execution results to snapshot as the baseline.
#[must_use]
pub fn snapshot_expectations(
    records: &[TestExecutionRecord],
) -> BTreeMap<String, ExpectationEntry> {
    let mut map = BTreeMap::new();
    for rec in records {
        map.insert(
            rec.id.clone(),
            ExpectationEntry {
                outcome: rec.outcome,
                note: rec.detail.clone(),
            },
        );
    }
    map
}

/// Parses an expectation baseline file created by [`encode_expectations`].
///
/// # Arguments
///
/// * `text` - UTF-8 baseline file contents.
///
/// # Errors
///
/// Returns [`CoblangError::ManifestFormat`] if any non-comment line is malformed.
pub fn decode_expectations(text: &str) -> Result<BTreeMap<String, ExpectationEntry>> {
    let mut map = BTreeMap::new();
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = raw.splitn(3, TAB).collect();
        let &[c0, c1, c2] = <&[&str; 3]>::try_from(cols.as_slice()).map_err(|_err| {
            CoblangError::ManifestFormat {
                line: coblang_common::LineNumber::from_one_based_clamped(line_no),
                message: String::from("expected 3 tab-separated columns in expectation file"),
            }
        })?;
        let outcome = TestOutcome::parse_token(c1, line_no)?;
        map.insert(
            String::from(c0),
            ExpectationEntry {
                outcome,
                note: String::from(c2),
            },
        );
    }
    Ok(map)
}

/// Completeness rule governing how executed test IDs are matched against baseline expectation keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompletenessPolicy {
    /// Require an exact `1:1` set match between executed `records` and baseline `expectations`.
    #[default]
    ExactSetParity,
    /// Allow `records` to cover a filtered subset of `expectations` (`--filter` or `--tag` active),
    /// while still requiring every executed test ID to exist in `expectations`.
    FilteredSubsetAllowed,
}

/// Zero-tolerance policy governing whether `XFAIL` or `SKIP` outcomes are permitted during a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NonPassTolerance {
    /// Permit `XFAIL` and `SKIP` only when explicitly recorded with identical status in the baseline.
    #[default]
    BaselineAllowed,
    /// Forbid any `XFAIL` outcome (`--require-zero-xfail`).
    ForbidXFail,
    /// Forbid any `SKIP` outcome (`--require-zero-skip`).
    ForbidSkip,
    /// Forbid both `XFAIL` and `SKIP` outcomes (`--require-all-pass`).
    RequireAllPass,
}

impl NonPassTolerance {
    /// Returns an updated [`NonPassTolerance`] that also forbids `XFAIL` outcomes.
    #[must_use]
    pub const fn with_forbid_xfail(self) -> Self {
        match self {
            Self::BaselineAllowed | Self::ForbidXFail => Self::ForbidXFail,
            Self::ForbidSkip | Self::RequireAllPass => Self::RequireAllPass,
        }
    }

    /// Returns an updated [`NonPassTolerance`] that also forbids `SKIP` outcomes.
    #[must_use]
    pub const fn with_forbid_skip(self) -> Self {
        match self {
            Self::BaselineAllowed | Self::ForbidSkip => Self::ForbidSkip,
            Self::ForbidXFail | Self::RequireAllPass => Self::RequireAllPass,
        }
    }

    /// Returns `true` when `XFAIL` outcomes are forbidden under this policy.
    #[must_use]
    pub const fn forbids_xfail(self) -> bool {
        matches!(self, Self::ForbidXFail | Self::RequireAllPass)
    }

    /// Returns `true` when `SKIP` outcomes are forbidden under this policy.
    #[must_use]
    pub const fn forbids_skip(self) -> bool {
        matches!(self, Self::ForbidSkip | Self::RequireAllPass)
    }
}

/// Combined ratchet enforcement configuration (`CompletenessPolicy` + `NonPassTolerance`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RatchetPolicy {
    /// Baseline key-completeness rule (`ExactSetParity` vs `FilteredSubsetAllowed`).
    pub completeness: CompletenessPolicy,
    /// Non-`PASS` tolerance rule (`BaselineAllowed`, `ForbidXFail`, `ForbidSkip`, or `RequireAllPass`).
    pub tolerance: NonPassTolerance,
}

impl RatchetPolicy {
    /// Default strict full-suite ratchet (`ExactSetParity` + `BaselineAllowed`).
    pub const STRICT: Self = Self {
        completeness: CompletenessPolicy::ExactSetParity,
        tolerance: NonPassTolerance::BaselineAllowed,
    };
}

/// Enforces the strict full-suite expectation ratchet across `records` and optional baseline `expectations`.
///
/// Fails on any `FAIL`, `XPASS`, `PASS -> XFAIL`/`SKIP` regression, `XFAIL`/`SKIP -> PASS` unrecorded
/// progression, `XFAIL <-> SKIP` status drift, untracked test ID, or unexecuted baseline entry.
///
/// # Arguments
///
/// * `records` - Executed test records.
/// * `expectations` - Optional baseline expectation map to compare against.
///
/// # Errors
///
/// Returns [`CoblangError::RatchetViolation`] when any regression, drift, `FAIL`, `XPASS`, or set mismatch occurs.
pub fn verify_ratchet(
    records: &[TestExecutionRecord],
    expectations: Option<&BTreeMap<String, ExpectationEntry>>,
) -> Result<()> {
    verify_ratchet_with_policy(records, expectations, RatchetPolicy::STRICT)
}

/// Enforces the expectation ratchet under an explicit [`RatchetPolicy`].
///
/// # Arguments
///
/// * `records` - Executed test records.
/// * `expectations` - Optional baseline expectation map to compare against.
/// * `policy` - Active completeness and zero-tolerance policy.
///
/// # Errors
///
/// Returns [`CoblangError::RatchetViolation`] when any policy rule is violated.
pub fn verify_ratchet_with_policy(
    records: &[TestExecutionRecord],
    expectations: Option<&BTreeMap<String, ExpectationEntry>>,
    policy: RatchetPolicy,
) -> Result<()> {
    let mut violations = Vec::new();
    let mut executed_ids = BTreeSet::new();

    for rec in records {
        executed_ids.insert(rec.id.as_str());
        if rec.outcome == TestOutcome::Fail {
            violations.push(format!("FAIL {}: {}", rec.id, rec.detail));
            continue;
        }
        if rec.outcome == TestOutcome::XPass {
            violations.push(format!("XPASS {}: {}", rec.id, rec.detail));
            continue;
        }
        if policy.tolerance.forbids_xfail() && rec.outcome == TestOutcome::XFail {
            violations.push(format!("FORBIDDEN XFAIL {}: {}", rec.id, rec.detail));
        }
        if policy.tolerance.forbids_skip() && rec.outcome == TestOutcome::Skip {
            violations.push(format!("FORBIDDEN SKIP {}: {}", rec.id, rec.detail));
        }
        if let Some(exp_map) = expectations {
            let Some(baseline) = exp_map.get(&rec.id) else {
                violations.push(format!(
                    "UNTRACKED TEST {}: missing from expectation baseline (observed {})",
                    rec.id,
                    rec.outcome.as_str()
                ));
                continue;
            };
            match (baseline.outcome, rec.outcome) {
                (TestOutcome::Pass, actual) if actual != TestOutcome::Pass => {
                    violations.push(format!(
                        "REGRESSION {}: baseline PASS became {} ({})",
                        rec.id,
                        actual.as_str(),
                        rec.detail
                    ));
                }
                (TestOutcome::XFail, TestOutcome::Pass) => {
                    violations.push(format!(
                        "UNRECORDED PROGRESSION {}: baseline XFAIL became PASS (update baseline!)",
                        rec.id
                    ));
                }
                (TestOutcome::Skip, TestOutcome::Pass) => {
                    violations.push(format!(
                        "UNRECORDED PROGRESSION {}: baseline SKIP became PASS (update baseline!)",
                        rec.id
                    ));
                }
                (TestOutcome::XFail, TestOutcome::Skip)
                | (TestOutcome::Skip, TestOutcome::XFail) => {
                    violations.push(format!(
                        "STATUS DRIFT {}: baseline {} became {} ({})",
                        rec.id,
                        baseline.outcome.as_str(),
                        rec.outcome.as_str(),
                        rec.detail
                    ));
                }
                _ => {}
            }
        }
    }

    if let Some(exp_map) = expectations
        && policy.completeness == CompletenessPolicy::ExactSetParity
    {
        for (expected_id, entry) in exp_map {
            if !executed_ids.contains(expected_id.as_str()) {
                violations.push(format!(
                    "MISSING EXECUTION {expected_id}: expected {} in baseline but test was not executed",
                    entry.outcome.as_str()
                ));
            }
        }
    }

    if !violations.is_empty() {
        return Err(CoblangError::RatchetViolation {
            summary: violations.join("; "),
        });
    }
    Ok(())
}

/// Renders a Markdown scoreboard broken down by suite and [`FeatureTag`].
///
/// # Arguments
///
/// * `records` - Executed test records to summarize.
#[must_use]
pub fn render_summary_markdown(records: &[TestExecutionRecord]) -> String {
    let mut total = OutcomeCounts::default();
    let mut by_suite: BTreeMap<SuiteId, OutcomeCounts> = BTreeMap::new();
    let mut by_tag: BTreeMap<FeatureTag, OutcomeCounts> = BTreeMap::new();

    for rec in records {
        total.record(rec.outcome);
        by_suite.entry(rec.suite).or_default().record(rec.outcome);
        for &tag in &rec.feature_tags {
            by_tag.entry(tag).or_default().record(rec.outcome);
        }
    }

    let mut md = format!("# `coblang` Conformance Scoreboard{LF}{LF}");
    let _ignored = writeln!(md, "## Suite Summary{LF}");
    let _ignored = writeln!(md, "| Suite | Total | PASS | XFAIL | FAIL | XPASS | SKIP |");
    let _ignored = writeln!(md, "| :--- | ---: | ---: | ---: | ---: | ---: | ---: |");
    for (suite, c) in &by_suite {
        let _ignored = writeln!(
            md,
            "| `{}` | {} | {} | {} | {} | {} | {} |",
            suite.as_str(),
            c.total,
            c.pass,
            c.xfail,
            c.fail,
            c.xpass,
            c.skip
        );
    }
    let _ignored = writeln!(
        md,
        "| **TOTAL** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |{LF}",
        total.total, total.pass, total.xfail, total.fail, total.xpass, total.skip
    );

    let _ignored = writeln!(md, "## Capability & Feature Taxonomy{LF}");
    let _ignored = writeln!(
        md,
        "| Feature Tag | Total | PASS | XFAIL | FAIL | XPASS | SKIP |"
    );
    let _ignored = writeln!(md, "| :--- | ---: | ---: | ---: | ---: | ---: | ---: |");
    for (tag, c) in &by_tag {
        let _ignored = writeln!(
            md,
            "| `{}` | {} | {} | {} | {} | {} | {} |",
            tag.as_str(),
            c.total,
            c.pass,
            c.xfail,
            c.fail,
            c.xpass,
            c.skip
        );
    }
    md
}

/// Renders a deterministic JSON scoreboard broken down by suite and [`FeatureTag`].
///
/// # Arguments
///
/// * `records` - Executed test records to summarize.
#[must_use]
pub fn render_summary_json(records: &[TestExecutionRecord]) -> String {
    let mut total = OutcomeCounts::default();
    let mut by_suite: BTreeMap<SuiteId, OutcomeCounts> = BTreeMap::new();
    let mut by_tag: BTreeMap<FeatureTag, OutcomeCounts> = BTreeMap::new();
    for rec in records {
        total.record(rec.outcome);
        by_suite.entry(rec.suite).or_default().record(rec.outcome);
        for &tag in &rec.feature_tags {
            by_tag.entry(tag).or_default().record(rec.outcome);
        }
    }

    let fmt_counts = |c: &OutcomeCounts| -> String {
        format!(
            r#"{{"total":{},"pass":{},"xfail":{},"fail":{},"xpass":{},"skip":{}}}"#,
            c.total, c.pass, c.xfail, c.fail, c.xpass, c.skip
        )
    };

    let suites_json: Vec<String> = by_suite
        .iter()
        .map(|(s, c)| format!(r#""{}":{}"#, s.as_str(), fmt_counts(c)))
        .collect();
    let tags_json: Vec<String> = by_tag
        .iter()
        .map(|(t, c)| format!(r#""{}":{}"#, t.as_str(), fmt_counts(c)))
        .collect();

    format!(
        r#"{{"total":{},"suites":{{{}}},"tags":{{{}}}}}"#,
        fmt_counts(&total),
        suites_json.join(","),
        tags_json.join(",")
    )
}

/// Emits `.lit.test` wrapper files enabling `llvm-lit` to discover and run every manifest entry.
///
/// # Arguments
///
/// * `manifests` - Slice of manifests in `bundle_path`.
/// * `bundle_path` - Path to the manifest bundle passed to `coblang-test run-one`.
/// * `out_dir` - Directory into which `.lit.test` files are written.
///
/// # Errors
///
/// Returns [`CoblangError::Io`] if writing any `.lit.test` file fails.
pub fn emit_lit_wrappers(
    manifests: &[TestManifest],
    bundle_path: &Path,
    out_dir: &Path,
) -> Result<usize> {
    std::fs::create_dir_all(out_dir)?;
    for m in manifests {
        let rel = format!("{}.lit.test", m.id);
        if let Some((dir, _)) = rel.rsplit_once('/') {
            std::fs::create_dir_all(out_dir.join(dir))?;
        }
        let dest = out_dir.join(&rel);
        let mut content = format!(
            "# RUN: %coblang_test run-one --bundle '{}' --id '{}'{LF}",
            bundle_path.display(),
            m.id
        );
        if m.xfail_reason.is_some() {
            let _ignored = writeln!(content, "# XFAIL: *");
        }
        if m.skip_reason.is_some() {
            let _ignored = writeln!(content, "# UNSUPPORTED: true");
        }
        std::fs::write(dest, content)?;
    }
    Ok(manifests.len())
}
