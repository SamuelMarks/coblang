//! GitHub-Flavored Markdown comparison table renderer, surgical marker splicer, and JSON exporter.

use std::fmt::Write as _;

use coblang_common::{CoblangError, Result};
use coblang_xml_json::escape_json_string_into;

use crate::domain::{
    BenchmarkSuiteReport, BenchmarkWorkloadRow, ByteSize, CompilerModeMetrics, Microseconds,
    OracleSlotState, SampleStats,
};

/// Opening standalone HTML comment marker delimiting the auto-generated table in `BENCHMARKS.md`.
pub const BENCHMARK_TABLE_START: &str = "<!-- BENCHMARK_TABLE_START -->";

/// Closing standalone HTML comment marker delimiting the auto-generated table in `BENCHMARKS.md`.
pub const BENCHMARK_TABLE_END: &str = "<!-- BENCHMARK_TABLE_END -->";

/// Accumulator tracking suite-wide totals across an optional GNU COBOL oracle column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OracleAggregate {
    /// Number of workloads where this GNU compiler was active and measured.
    measured_count: u64,
    /// Sum of native execution medians across measured workloads.
    total_run: Microseconds,
    /// Sum of warm compilation medians across measured workloads.
    total_compile: Microseconds,
    /// Maximum execution Peak RSS across measured workloads.
    max_rss: ByteSize,
    /// Sum of linked executable sizes across measured workloads.
    total_bin: ByteSize,
}

impl OracleAggregate {
    /// Empty zero-initialized [`OracleAggregate`].
    const ZERO: Self = Self {
        measured_count: 0,
        total_run: Microseconds::ZERO,
        total_compile: Microseconds::ZERO,
        max_rss: ByteSize::ZERO,
        total_bin: ByteSize::ZERO,
    };

    /// Incorporates `slot` into the running aggregate when [`OracleSlotState::Measured`].
    ///
    /// # Arguments
    ///
    /// * `slot` - Per-workload GNU compiler state.
    fn record(&mut self, slot: &OracleSlotState) {
        match slot {
            OracleSlotState::Measured(m) => {
                self.measured_count = self.measured_count.saturating_add(1);
                self.total_run = self.total_run.saturating_add(m.execution.median);
                self.total_compile = self.total_compile.saturating_add(m.compile.median);
                self.max_rss = self.max_rss.max_with(m.execution.peak_rss);
                self.total_bin = self.total_bin.saturating_add(m.binary_size);
            }
            OracleSlotState::Unavailable { .. } => {}
        }
    }

    /// Formats `(total_run, total_compile, max_rss, avg_bin)` summary cells for this aggregate.
    fn summary_cells(&self) -> (String, String, String, String) {
        if self.measured_count == 0 {
            (
                String::from("N/A"),
                String::from("N/A"),
                String::from("N/A"),
                String::from("N/A"),
            )
        } else {
            (
                self.total_run.format_ms(),
                self.total_compile.format_ms(),
                self.max_rss.format_mib(),
                self.total_bin
                    .average_over(self.measured_count)
                    .format_kib(),
            )
        }
    }
}

/// Formats an [`OracleSlotState`] execution cell (`"12.34 ms ± 0.50 ms"` or `"N/A (reason)"`).
///
/// # Arguments
///
/// * `slot` - GNU compiler measurement state.
fn format_oracle_run_cell(slot: &OracleSlotState) -> String {
    match slot {
        OracleSlotState::Measured(m) => {
            format!(
                "{} ± {}",
                m.execution.median.format_ms(),
                m.execution.stddev.format_ms()
            )
        }
        OracleSlotState::Unavailable { reason } => format!("N/A ({reason})"),
    }
}

/// Formats an [`OracleSlotState`] warm compile latency sub-cell (`"45.00 ms"` or `"N/A"`).
///
/// # Arguments
///
/// * `slot` - GNU compiler measurement state.
fn format_oracle_compile_part(slot: &OracleSlotState) -> String {
    match slot {
        OracleSlotState::Measured(m) => m.compile.median.format_ms(),
        OracleSlotState::Unavailable { .. } => String::from("N/A"),
    }
}

/// Formats an [`OracleSlotState`] Peak RSS sub-cell (`"2.4 MiB"` or `"N/A"`).
///
/// # Arguments
///
/// * `slot` - GNU compiler measurement state.
fn format_oracle_rss_part(slot: &OracleSlotState) -> String {
    match slot {
        OracleSlotState::Measured(m) => m.execution.peak_rss.format_mib(),
        OracleSlotState::Unavailable { .. } => String::from("N/A"),
    }
}

/// Formats an [`OracleSlotState`] binary size sub-cell (`"128 KiB"` or `"N/A"`).
///
/// # Arguments
///
/// * `slot` - GNU compiler measurement state.
fn format_oracle_bin_part(slot: &OracleSlotState) -> String {
    match slot {
        OracleSlotState::Measured(m) => m.binary_size.format_kib(),
        OracleSlotState::Unavailable { .. } => String::from("N/A"),
    }
}

/// Formats a `coblang` execution latency cell including relative ratios against active GNU compilers.
///
/// # Arguments
///
/// * `cand` - `coblang` (`-O2` or `-O3`) execution stats.
/// * `cobc` - `GnuCOBOL` (`cobc`) slot state.
/// * `gcobol` - `GCC COBOL` (`gcobol`) slot state.
fn format_coblang_run_cell(
    cand: &SampleStats,
    cobc: &OracleSlotState,
    gcobol: &OracleSlotState,
) -> String {
    let cobc_ratio = match cobc {
        OracleSlotState::Measured(m) => {
            format!("**{}**", cand.median.format_speed_ratio(m.execution.median))
        }
        OracleSlotState::Unavailable { .. } => String::from("N/A"),
    };
    let gcob_ratio = match gcobol {
        OracleSlotState::Measured(m) => {
            format!("**{}**", cand.median.format_speed_ratio(m.execution.median))
        }
        OracleSlotState::Unavailable { .. } => String::from("N/A"),
    };
    format!(
        "{} ± {} ({cobc_ratio} / {gcob_ratio})",
        cand.median.format_ms(),
        cand.stddev.format_ms()
    )
}

/// Appends one formatted [`BenchmarkWorkloadRow`] line onto `out`.
///
/// # Arguments
///
/// * `out` - Destination Markdown buffer.
/// * `row` - Workload measurements across all compiler slots.
fn append_workload_row(out: &mut String, row: &BenchmarkWorkloadRow) {
    let label = row.stem.display_label();
    let cobc_run = format_oracle_run_cell(&row.cobc);
    let gcob_run = format_oracle_run_cell(&row.gcobol);
    let o2_run = format_coblang_run_cell(&row.coblang_o2.execution, &row.cobc, &row.gcobol);
    let o3_run = format_coblang_run_cell(&row.coblang_o3.execution, &row.cobc, &row.gcobol);
    let cmp_cell = format!(
        "{} / {} / {} / {}",
        format_oracle_compile_part(&row.cobc),
        format_oracle_compile_part(&row.gcobol),
        row.coblang_o2.compile.median.format_ms(),
        row.coblang_o3.compile.median.format_ms()
    );
    let rss_cell = format!(
        "{} / {} / {} / {}",
        format_oracle_rss_part(&row.cobc),
        format_oracle_rss_part(&row.gcobol),
        row.coblang_o2.execution.peak_rss.format_mib(),
        row.coblang_o3.execution.peak_rss.format_mib()
    );
    let bin_cell = format!(
        "{} / {} / {} / {}",
        format_oracle_bin_part(&row.cobc),
        format_oracle_bin_part(&row.gcobol),
        row.coblang_o2.binary_size.format_kib(),
        row.coblang_o3.binary_size.format_kib()
    );
    let _ = writeln!(
        out,
        "| `{label}` | {cobc_run} | {gcob_run} | {o2_run} | {o3_run} | {cmp_cell} | {rss_cell} | {bin_cell} |"
    );
}

/// Formats a suite-total speed ratio cell against an [`OracleAggregate`].
///
/// # Arguments
///
/// * `cand_total` - Summed `coblang` execution duration.
/// * `agg` - Summed GNU compiler aggregate.
fn format_aggregate_ratio(cand_total: Microseconds, agg: &OracleAggregate) -> String {
    if agg.measured_count == 0 {
        String::from("N/A")
    } else {
        cand_total.format_speed_ratio(agg.total_run)
    }
}

/// Renders a GitHub-Flavored Markdown comparison table comparing `coblang` (`-O2`, `-O3`) against `cobc` and `gcobol`.
///
/// # Arguments
///
/// * `rows` - Ordered slice of workload measurement rows.
/// * `cobc_header` - Calibrated `cobc` header label (e.g. `"cobc 3.2.0"` or `"cobc N/A"`).
/// * `gcobol_header` - Calibrated `gcobol` header label (e.g. `"gcobol 16.0"` or `"gcobol N/A"`).
#[must_use]
pub fn render_benchmark_table(
    rows: &[BenchmarkWorkloadRow],
    cobc_header: &str,
    gcobol_header: &str,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "| Benchmark | GnuCOBOL (`{cobc_header}`) Run | GCC (`{gcobol_header}`) Run | `coblang -O2` Run (vs `cobc` / `gcobol`) | `coblang -O3` Run (vs `cobc` / `gcobol`) | Compile Warm (`cobc` / `gcobol` / `-O2` / `-O3`) | Peak RSS (`cobc` / `gcobol` / `-O2` / `-O3`) | Binary Size (`cobc` / `gcobol` / `-O2` / `-O3`) |"
    );
    let _ = writeln!(
        out,
        "| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );

    let mut cobc_agg = OracleAggregate::ZERO;
    let mut gcob_agg = OracleAggregate::ZERO;
    let mut sum_o2_run = Microseconds::ZERO;
    let mut sum_o3_run = Microseconds::ZERO;
    let mut sum_o2_cmp = Microseconds::ZERO;
    let mut sum_o3_cmp = Microseconds::ZERO;
    let mut max_o2_rss = ByteSize::ZERO;
    let mut max_o3_rss = ByteSize::ZERO;
    let mut sum_o2_bin = ByteSize::ZERO;
    let mut sum_o3_bin = ByteSize::ZERO;

    for row in rows {
        append_workload_row(&mut out, row);
        cobc_agg.record(&row.cobc);
        gcob_agg.record(&row.gcobol);
        sum_o2_run = sum_o2_run.saturating_add(row.coblang_o2.execution.median);
        sum_o3_run = sum_o3_run.saturating_add(row.coblang_o3.execution.median);
        sum_o2_cmp = sum_o2_cmp.saturating_add(row.coblang_o2.compile.median);
        sum_o3_cmp = sum_o3_cmp.saturating_add(row.coblang_o3.compile.median);
        max_o2_rss = max_o2_rss.max_with(row.coblang_o2.execution.peak_rss);
        max_o3_rss = max_o3_rss.max_with(row.coblang_o3.execution.peak_rss);
        sum_o2_bin = sum_o2_bin.saturating_add(row.coblang_o2.binary_size);
        sum_o3_bin = sum_o3_bin.saturating_add(row.coblang_o3.binary_size);
    }

    let row_count = u64::try_from(rows.len()).unwrap_or(1).max(1);
    let (cobc_tot_run, cobc_tot_cmp, cobc_max_rss, cobc_avg_bin) = cobc_agg.summary_cells();
    let (gcob_tot_run, gcob_tot_cmp, gcob_max_rss, gcob_avg_bin) = gcob_agg.summary_cells();

    let o2_ratios = format!(
        "{} / {}",
        format_aggregate_ratio(sum_o2_run, &cobc_agg),
        format_aggregate_ratio(sum_o2_run, &gcob_agg)
    );
    let o3_ratios = format!(
        "{} / {}",
        format_aggregate_ratio(sum_o3_run, &cobc_agg),
        format_aggregate_ratio(sum_o3_run, &gcob_agg)
    );

    let _ = writeln!(
        out,
        "| **TOTAL / MAX-RSS / AVG-SIZE** | **{cobc_tot_run}** | **{gcob_tot_run}** | **{} ({o2_ratios})** | **{} ({o3_ratios})** | **{cobc_tot_cmp} / {gcob_tot_cmp} / {} / {}** | **{cobc_max_rss} / {gcob_max_rss} / {} / {}** | **{cobc_avg_bin} / {gcob_avg_bin} / {} / {}** |",
        sum_o2_run.format_ms(),
        sum_o3_run.format_ms(),
        sum_o2_cmp.format_ms(),
        sum_o3_cmp.format_ms(),
        max_o2_rss.format_mib(),
        max_o3_rss.format_mib(),
        sum_o2_bin.average_over(row_count).format_kib(),
        sum_o3_bin.average_over(row_count).format_kib(),
    );
    out
}

/// Line-scanner state machine used by [`upsert_benchmark_table_in_markdown`].
enum MarkerScanState {
    /// Scanning document lines before standalone [`BENCHMARK_TABLE_START`].
    BeforeStart,
    /// Skipping old table lines until standalone [`BENCHMARK_TABLE_END`].
    InsideTable,
    /// Preserving all trailing document lines verbatim after [`BENCHMARK_TABLE_END`].
    AfterEnd,
}

/// Replaces **only** the region bounded by standalone [`BENCHMARK_TABLE_START`] and [`BENCHMARK_TABLE_END`] lines.
///
/// Inline backticked mentions of the markers inside prose paragraphs remain untouched.
///
/// # Arguments
///
/// * `path_label` - Target Markdown path string attached to [`CoblangError::BenchmarkMarkdownMarkers`].
/// * `markdown` - Existing UTF-8 Markdown document contents.
/// * `rendered_table` - Freshly rendered Markdown table produced by [`render_benchmark_table`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkMarkdownMarkers`] if either standalone marker is missing or out of order.
pub fn upsert_benchmark_table_in_markdown(
    path_label: &str,
    markdown: &str,
    rendered_table: &str,
) -> Result<String> {
    let mut state = MarkerScanState::BeforeStart;
    let mut before_lines: Vec<&str> = Vec::new();
    let mut after_lines: Vec<&str> = Vec::new();

    for line in markdown.split('\n') {
        match state {
            MarkerScanState::BeforeStart => {
                if line.trim() == BENCHMARK_TABLE_START {
                    state = MarkerScanState::InsideTable;
                } else {
                    before_lines.push(line);
                }
            }
            MarkerScanState::InsideTable => {
                if line.trim() == BENCHMARK_TABLE_END {
                    state = MarkerScanState::AfterEnd;
                }
            }
            MarkerScanState::AfterEnd => {
                after_lines.push(line);
            }
        }
    }

    match state {
        MarkerScanState::BeforeStart => Err(CoblangError::BenchmarkMarkdownMarkers {
            path: path_label.to_owned(),
            message: format!("missing standalone `{BENCHMARK_TABLE_START}` line"),
        }),
        MarkerScanState::InsideTable => Err(CoblangError::BenchmarkMarkdownMarkers {
            path: path_label.to_owned(),
            message: format!(
                "missing standalone `{BENCHMARK_TABLE_END}` line after `{BENCHMARK_TABLE_START}`"
            ),
        }),
        MarkerScanState::AfterEnd => {
            let trimmed = rendered_table.trim();
            let mut out_lines: Vec<&str> = Vec::with_capacity(
                before_lines
                    .len()
                    .saturating_add(after_lines.len())
                    .saturating_add(5),
            );
            out_lines.extend_from_slice(&before_lines);
            out_lines.push(BENCHMARK_TABLE_START);
            out_lines.push("");
            out_lines.push(trimmed);
            out_lines.push("");
            out_lines.push(BENCHMARK_TABLE_END);
            out_lines.extend_from_slice(&after_lines);
            Ok(out_lines.join("\n"))
        }
    }
}

/// Appends a JSON-escaped quoted string literal onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `raw` - Unescaped string value.
fn push_json_str(out: &mut String, raw: &str) {
    out.push('"');
    escape_json_string_into(out, raw);
    out.push('"');
}

/// Appends a serialized [`CompilerModeMetrics`] JSON object onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `metrics` - Compiler telemetry to serialize.
fn push_mode_metrics_json(out: &mut String, metrics: &CompilerModeMetrics) {
    let _ = write!(
        out,
        "{{\"compile_median_us\":{},\"compile_stddev_us\":{},\"compile_peak_rss_bytes\":{},\"run_median_us\":{},\"run_stddev_us\":{},\"run_peak_rss_bytes\":{},\"binary_bytes\":{}}}",
        metrics.compile.median.as_u64(),
        metrics.compile.stddev.as_u64(),
        metrics.compile.peak_rss.as_u64(),
        metrics.execution.median.as_u64(),
        metrics.execution.stddev.as_u64(),
        metrics.execution.peak_rss.as_u64(),
        metrics.binary_size.as_u64(),
    );
}

/// Appends a serialized [`OracleSlotState`] JSON value (`{...}` or `null`) onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `slot` - GNU compiler slot state.
fn push_oracle_slot_json(out: &mut String, slot: &OracleSlotState) {
    match slot {
        OracleSlotState::Measured(m) => push_mode_metrics_json(out, m),
        OracleSlotState::Unavailable { .. } => out.push_str("null"),
    }
}

/// Renders a deterministic RFC 8259 JSON summary document for `report`.
///
/// # Arguments
///
/// * `report` - Completed [`BenchmarkSuiteReport`].
#[must_use]
pub fn render_benchmark_json(report: &BenchmarkSuiteReport) -> String {
    let mut out = String::from("{\n  \"coblang_version\": ");
    push_json_str(&mut out, &report.coblang_version);
    out.push_str(",\n  \"cobc_header\": ");
    push_json_str(&mut out, &report.cobc_header);
    out.push_str(",\n  \"gcobol_header\": ");
    push_json_str(&mut out, &report.gcobol_header);
    out.push_str(",\n  \"workloads\": [");
    for (idx, row) in report.rows.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("\n    {\"workload\": ");
        push_json_str(&mut out, row.stem.as_str());
        out.push_str(", \"cobc\": ");
        push_oracle_slot_json(&mut out, &row.cobc);
        out.push_str(", \"gcobol\": ");
        push_oracle_slot_json(&mut out, &row.gcobol);
        out.push_str(", \"coblang_o2\": ");
        push_mode_metrics_json(&mut out, &row.coblang_o2);
        out.push_str(", \"coblang_o3\": ");
        push_mode_metrics_json(&mut out, &row.coblang_o3);
        out.push('}');
    }
    out.push_str("\n  ]\n}\n");
    out
}
