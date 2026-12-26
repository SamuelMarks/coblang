//! GitHub-Flavored Markdown comparison table renderer, surgical marker splicer, and JSON exporter.

use std::fmt::Write as _;

use coblang_common::{CoblangError, Result};
use coblang_xml_json::escape_json_string_into;

use crate::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteReport, BenchmarkWorkloadRow, ByteSize,
    CompilerModeMetrics, GeometricMeanStats, Microseconds, OracleSlotState, ReleaseTagName,
    RunnerHardwareMetadata, SampleStats, WasmWorkloadMetrics,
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
    const fn record(&mut self, slot: &OracleSlotState) {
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
    let _ignored = writeln!(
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

/// Provenance headers attached to a rendered single-host benchmark comparison table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BenchmarkTableMeta<'a> {
    /// Host OS and CPU architecture where measurements were collected.
    pub platform: BenchmarkHostPlatform,
    /// Calibrated `coblang --version` banner.
    pub coblang_version: &'a str,
    /// Calibrated `GnuCOBOL` (`cobc`) header label.
    pub cobc_header: &'a str,
    /// Calibrated `GCC COBOL` (`gcobol`) header label.
    pub gcobol_header: &'a str,
}

/// Paired execution and compilation geometric-mean accumulators across a workload slice.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SuiteGeomeanBundle {
    /// `coblang -O2` vs. `cobc` native execution ratios.
    run_o2_cobc: GeometricMeanStats,
    /// `coblang -O2` vs. `gcobol` native execution ratios.
    run_o2_gcob: GeometricMeanStats,
    /// `coblang -O3` vs. `cobc` native execution ratios.
    run_o3_cobc: GeometricMeanStats,
    /// `coblang -O3` vs. `gcobol` native execution ratios.
    run_o3_gcob: GeometricMeanStats,
    /// `coblang -O2` vs. `cobc` warm compile ratios.
    cmp_o2_cobc: GeometricMeanStats,
    /// `coblang -O3` vs. `cobc` warm compile ratios.
    cmp_o3_cobc: GeometricMeanStats,
    /// `coblang -O2` vs. `gcobol` warm compile ratios.
    cmp_o2_gcob: GeometricMeanStats,
    /// `coblang -O3` vs. `gcobol` warm compile ratios.
    cmp_o3_gcob: GeometricMeanStats,
}

impl SuiteGeomeanBundle {
    /// Accumulates execution and warm-compile geometric means across `rows`.
    ///
    /// # Arguments
    ///
    /// * `rows` - Ordered slice of workload measurement rows.
    fn compute(rows: &[BenchmarkWorkloadRow]) -> Self {
        let mut bundle = Self {
            run_o2_cobc: GeometricMeanStats::ZERO,
            run_o2_gcob: GeometricMeanStats::ZERO,
            run_o3_cobc: GeometricMeanStats::ZERO,
            run_o3_gcob: GeometricMeanStats::ZERO,
            cmp_o2_cobc: GeometricMeanStats::ZERO,
            cmp_o3_cobc: GeometricMeanStats::ZERO,
            cmp_o2_gcob: GeometricMeanStats::ZERO,
            cmp_o3_gcob: GeometricMeanStats::ZERO,
        };
        for row in rows {
            if let OracleSlotState::Measured(m) = &row.cobc {
                bundle
                    .run_o2_cobc
                    .record_pair(row.coblang_o2.execution.median, m.execution.median);
                bundle
                    .run_o3_cobc
                    .record_pair(row.coblang_o3.execution.median, m.execution.median);
                bundle
                    .cmp_o2_cobc
                    .record_pair(row.coblang_o2.compile.median, m.compile.median);
                bundle
                    .cmp_o3_cobc
                    .record_pair(row.coblang_o3.compile.median, m.compile.median);
            }
            if let OracleSlotState::Measured(m) = &row.gcobol {
                bundle
                    .run_o2_gcob
                    .record_pair(row.coblang_o2.execution.median, m.execution.median);
                bundle
                    .run_o3_gcob
                    .record_pair(row.coblang_o3.execution.median, m.execution.median);
                bundle
                    .cmp_o2_gcob
                    .record_pair(row.coblang_o2.compile.median, m.compile.median);
                bundle
                    .cmp_o3_gcob
                    .record_pair(row.coblang_o3.compile.median, m.compile.median);
            }
        }
        bundle
    }
}

/// Renders a GitHub-Flavored Markdown comparison table with host provenance, geometric means, and win counts.
///
/// # Arguments
///
/// * `rows` - Ordered slice of workload measurement rows.
/// * `meta` - Host platform and calibrated compiler header metadata.
#[must_use]
pub fn render_benchmark_table_with_meta(
    rows: &[BenchmarkWorkloadRow],
    meta: &BenchmarkTableMeta<'_>,
) -> String {
    let mut out = String::new();
    let _ignored = writeln!(
        out,
        "> **Host Platform**: `{}` (`{}`) | **Compilers**: `{}` (`-O2`, `-O3`), `{}`, `{}`",
        meta.platform.display_name(),
        meta.platform.target_triple(),
        meta.coblang_version,
        meta.cobc_header,
        meta.gcobol_header,
    );
    out.push('\n');
    let _ignored = writeln!(
        out,
        "| Benchmark | GnuCOBOL (`{}`) Run | GCC (`{}`) Run | `coblang -O2` Run (vs `cobc` / `gcobol`) | `coblang -O3` Run (vs `cobc` / `gcobol`) | Compile Warm (`cobc` / `gcobol` / `-O2` / `-O3`) | Peak RSS (`cobc` / `gcobol` / `-O2` / `-O3`) | Binary Size (`cobc` / `gcobol` / `-O2` / `-O3`) |",
        meta.cobc_header, meta.gcobol_header,
    );
    let _ignored = writeln!(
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

    let gm = SuiteGeomeanBundle::compute(rows);
    let _ignored = writeln!(
        out,
        "| **GEOMEAN / WINS (<1.00x)** | **baseline** | **baseline** | **{} / {}** | **{} / {}** | **vs `cobc`: {} / {} · vs `gcobol`: {} / {}** | **—** | **—** |",
        gm.run_o2_cobc.format_geomean_with_wins(),
        gm.run_o2_gcob.format_geomean_with_wins(),
        gm.run_o3_cobc.format_geomean_with_wins(),
        gm.run_o3_gcob.format_geomean_with_wins(),
        gm.cmp_o2_cobc.format_geomean_only(),
        gm.cmp_o3_cobc.format_geomean_only(),
        gm.cmp_o2_gcob.format_geomean_only(),
        gm.cmp_o3_gcob.format_geomean_only(),
    );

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

    let _ignored = writeln!(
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
    append_wasm_subtable_if_present(&mut out, rows);
    out
}

/// Appends the WebAssembly JIT, Cranelift `.cwasm` AOT, and `-Oz` `.wasm`/`.wasm.gz` size sub-table
/// onto `out` whenever at least one row carries [`WasmWorkloadMetrics`].
///
/// # Arguments
///
/// * `out` - Destination Markdown buffer.
/// * `rows` - Ordered workload rows.
fn append_wasm_subtable_if_present(out: &mut String, rows: &[BenchmarkWorkloadRow]) {
    if !rows.iter().any(|r| r.wasm.is_some()) {
        return;
    }
    let _ignored = writeln!(
        out,
        "\n#### WebAssembly (`wasm32-wasip1` / Wasmtime) JIT, Cranelift AOT & Binary-Size Telemetry\n"
    );
    let _ignored = writeln!(
        out,
        "| Workload | WASM `-O2` (JIT) | WASM `-O3 +simd128 +lto` (JIT) | WASM `-O3` Cranelift AOT (`.cwasm`) | `-O3` AOT vs `-O2` JIT | Raw `.wasm` (`-O2` / `-O3` / `-Oz`) | Gzip `.wasm.gz` (`-Oz`) |"
    );
    let _ignored = writeln!(out, "| :--- | ---: | ---: | ---: | ---: | ---: | ---: |");
    let mut count = 0_u64;
    let mut sum_o2 = Microseconds::ZERO;
    let mut sum_o3_jit = Microseconds::ZERO;
    let mut sum_o3_aot = Microseconds::ZERO;
    let mut sum_oz_raw = ByteSize::ZERO;
    let mut sum_oz_gz = ByteSize::ZERO;

    for row in rows {
        if let Some(w) = &row.wasm {
            count = count.saturating_add(1);
            sum_o2 = sum_o2.saturating_add(w.o2_jit.execution.median);
            sum_o3_jit = sum_o3_jit.saturating_add(w.o3_jit.execution.median);
            sum_o3_aot = sum_o3_aot.saturating_add(w.o3_aot_execution.median);
            sum_oz_raw = sum_oz_raw.saturating_add(w.oz_raw_bytes);
            sum_oz_gz = sum_oz_gz.saturating_add(w.oz_gzip_bytes);
            let _ignored = writeln!(
                out,
                "| `{}` | {} ± {} | {} ± {} | {} ± {} | **{}** | {} / {} / {} | **{}** |",
                row.stem.display_label(),
                w.o2_jit.execution.median.format_ms(),
                w.o2_jit.execution.stddev.format_ms(),
                w.o3_jit.execution.median.format_ms(),
                w.o3_jit.execution.stddev.format_ms(),
                w.o3_aot_execution.median.format_ms(),
                w.o3_aot_execution.stddev.format_ms(),
                w.o3_aot_execution
                    .median
                    .format_speed_ratio(w.o2_jit.execution.median),
                w.o2_jit.binary_size.format_kib(),
                w.o3_jit.binary_size.format_kib(),
                w.oz_raw_bytes.format_kib(),
                w.oz_gzip_bytes.format_kib(),
            );
        }
    }
    let _ignored = writeln!(
        out,
        "| **TOTAL / AVG-SIZE** | **{}** | **{}** | **{}** | **{}** | **avg `-Oz`: {}** | **avg `.wasm.gz`: {}** |",
        sum_o2.format_ms(),
        sum_o3_jit.format_ms(),
        sum_o3_aot.format_ms(),
        sum_o3_aot.format_speed_ratio(sum_o2),
        sum_oz_raw.average_over(count).format_kib(),
        sum_oz_gz.average_over(count).format_kib(),
    );
}

/// Renders a GitHub-Flavored Markdown comparison table using the active host platform and `"coblang"` label.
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
    let meta = BenchmarkTableMeta {
        platform: BenchmarkHostPlatform::current_host(),
        coblang_version: "coblang",
        cobc_header,
        gcobol_header,
    };
    render_benchmark_table_with_meta(rows, &meta)
}

/// Renders a multi-platform GitHub Release Markdown summary table across one or more [`BenchmarkSuiteReport`]s.
///
/// # Arguments
///
/// * `reports` - Per-platform benchmark suite reports collected across CI runners.
#[must_use]
pub fn render_multi_platform_summary_table(reports: &[BenchmarkSuiteReport]) -> String {
    let mut out = String::new();
    let _ignored = writeln!(
        out,
        "| Platform | Target Triple | GNU Oracles (`cobc` / `gcobol`) | Workloads | `coblang -O2` Geomean [Wins] (`cobc` / `gcobol`) | `coblang -O3` Geomean [Wins] (`cobc` / `gcobol`) | Max Peak RSS (`-O2` / `-O3`) | Avg Binary Size (`-O2` / `-O3`) |"
    );
    let _ignored = writeln!(
        out,
        "| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: |"
    );

    for rep in reports {
        let gm = SuiteGeomeanBundle::compute(&rep.rows);
        let row_count = u64::try_from(rep.rows.len()).unwrap_or(1).max(1);
        let mut max_o2_rss = ByteSize::ZERO;
        let mut max_o3_rss = ByteSize::ZERO;
        let mut sum_o2_bin = ByteSize::ZERO;
        let mut sum_o3_bin = ByteSize::ZERO;
        for row in &rep.rows {
            max_o2_rss = max_o2_rss.max_with(row.coblang_o2.execution.peak_rss);
            max_o3_rss = max_o3_rss.max_with(row.coblang_o3.execution.peak_rss);
            sum_o2_bin = sum_o2_bin.saturating_add(row.coblang_o2.binary_size);
            sum_o3_bin = sum_o3_bin.saturating_add(row.coblang_o3.binary_size);
        }
        let _ignored = writeln!(
            out,
            "| **{}** | `{}` | `{}` / `{}` | {} | **{} / {}** | **{} / {}** | {} / {} | {} / {} |",
            rep.platform.display_name(),
            rep.platform.target_triple(),
            rep.cobc_header,
            rep.gcobol_header,
            rep.rows.len(),
            gm.run_o2_cobc.format_geomean_with_wins(),
            gm.run_o2_gcob.format_geomean_with_wins(),
            gm.run_o3_cobc.format_geomean_with_wins(),
            gm.run_o3_gcob.format_geomean_with_wins(),
            max_o2_rss.format_mib(),
            max_o3_rss.format_mib(),
            sum_o2_bin.average_over(row_count).format_kib(),
            sum_o3_bin.average_over(row_count).format_kib(),
        );
    }
    out
}

/// Renders a complete GitHub Release & CI `$GITHUB_STEP_SUMMARY` Markdown section embedding
/// the cross-platform executive summary table and expandable per-platform full workload tables.
///
/// # Arguments
///
/// * `tag` - Validated [`ReleaseTagName`] rendered in the section title.
/// * `reports` - Canonicalized per-platform [`BenchmarkSuiteReport`] slice.
#[must_use]
pub fn render_release_benchmark_section(
    tag: &ReleaseTagName,
    reports: &[BenchmarkSuiteReport],
) -> String {
    let mut out = String::new();
    let _ignored = writeln!(
        out,
        "## Multi-Platform Compiler & Runtime Benchmarks (`{}`)\n",
        tag.as_str()
    );
    let _ignored = writeln!(
        out,
        "All workloads were compiled and timed natively via `hyperfine --shell=none` inside isolated per-compiler sandboxes after verifying exact byte-for-byte `stdout` parity across `coblang -O2`, `coblang -O3`, and every active GNU COBOL compiler (`cobc -O2`, `gcobol -O2`). Ratios `< 1.00x` indicate `coblang` ran faster than the reference compiler; `GEOMEAN [W/N]` reports the unweighted geometric mean across all `N` workloads alongside the count `W` where `coblang < 1.00x`.\n"
    );
    let _ignored = writeln!(out, "### Cross-Platform Executive Summary\n");
    out.push_str(&render_multi_platform_summary_table(reports));
    out.push('\n');
    let _ignored = writeln!(out, "### Per-Platform Full Workload Tables\n");
    for rep in reports {
        let _ignored = writeln!(
            out,
            "<details>\n<summary><strong>Full {}-Workload Table — {} (<code>{}</code>)</strong></summary>\n",
            rep.rows.len(),
            rep.platform.display_name(),
            rep.platform.target_triple(),
        );
        out.push_str(rep.rendered_table.trim_end());
        out.push('\n');
        let _ignored = writeln!(out, "</details>\n");
    }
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
            path: std::path::PathBuf::from(path_label),
            message: format!("missing standalone `{BENCHMARK_TABLE_START}` line"),
        }),
        MarkerScanState::InsideTable => Err(CoblangError::BenchmarkMarkdownMarkers {
            path: std::path::PathBuf::from(path_label),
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
    escape_json_string_into(out, raw);
}

/// Appends a serialized [`CompilerModeMetrics`] JSON object onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `metrics` - Compiler telemetry to serialize.
fn push_mode_metrics_json(out: &mut String, metrics: &CompilerModeMetrics) {
    let _ignored = write!(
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

/// Appends serialized [`WasmWorkloadMetrics`] JSON fields onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `wasm` - WebAssembly JIT/AOT/size telemetry record.
fn push_wasm_metrics_json(out: &mut String, wasm: &WasmWorkloadMetrics) {
    out.push_str("{\"o2_jit\":");
    push_mode_metrics_json(out, &wasm.o2_jit);
    out.push_str(",\"o3_jit\":");
    push_mode_metrics_json(out, &wasm.o3_jit);
    let _ignored = write!(
        out,
        ",\"o3_aot_median_us\":{},\"o3_aot_stddev_us\":{},\"o3_aot_peak_rss_bytes\":{},\"cwasm_bytes\":{},\"oz_raw_bytes\":{},\"oz_gzip_bytes\":{}}}",
        wasm.o3_aot_execution.median.as_u64(),
        wasm.o3_aot_execution.stddev.as_u64(),
        wasm.o3_aot_execution.peak_rss.as_u64(),
        wasm.cwasm_aot_bytes.as_u64(),
        wasm.oz_raw_bytes.as_u64(),
        wasm.oz_gzip_bytes.as_u64(),
    );
}

/// Appends a serialized [`OracleSlotState`] JSON value (`{...}`, `{"unavailable_reason":...}`, or `null`) onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `slot` - GNU compiler slot state.
fn push_oracle_slot_json(out: &mut String, slot: &OracleSlotState) {
    match slot {
        OracleSlotState::Measured(m) => push_mode_metrics_json(out, m),
        OracleSlotState::Unavailable { reason } if reason == "not installed" => {
            out.push_str("null");
        }
        OracleSlotState::Unavailable { reason } => {
            out.push_str("{\"unavailable_reason\":");
            push_json_str(out, reason);
            out.push('}');
        }
    }
}

/// Appends serialized optional [`RunnerHardwareMetadata`] (`{...}` or `null`) onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `hardware` - Optional hardware metadata record.
fn push_hardware_json(out: &mut String, hardware: Option<&RunnerHardwareMetadata>) {
    match hardware {
        None => out.push_str("null"),
        Some(hw) => {
            out.push_str("{\"os_version\":");
            push_json_str(out, &hw.os_version);
            out.push_str(",\"cpu_model\":");
            push_json_str(out, &hw.cpu_model);
            let _ignored = write!(out, ",\"logical_cores\":{}", hw.logical_cores.get());
            out.push_str(",\"llvm_version\":");
            push_json_str(out, &hw.llvm_version);
            out.push_str(",\"hyperfine_version\":");
            push_json_str(out, &hw.hyperfine_version);
            out.push('}');
        }
    }
}

/// Appends a JSON number (`0.1234`) or `null` for a [`GeometricMeanStats`] accumulator onto `out`.
///
/// # Arguments
///
/// * `out` - Destination JSON buffer.
/// * `stats` - Geometric-mean accumulator.
fn push_optional_geomean_json(out: &mut String, stats: &GeometricMeanStats) {
    match stats.geomean_ratio() {
        Some(ratio) => {
            let _ignored = write!(out, "{ratio:.4}");
        }
        None => out.push_str("null"),
    }
}

/// Renders a deterministic RFC 8259 JSON summary document for `report`.
///
/// # Arguments
///
/// * `report` - Completed [`BenchmarkSuiteReport`].
#[must_use]
pub fn render_benchmark_json(report: &BenchmarkSuiteReport) -> String {
    let gm = SuiteGeomeanBundle::compute(&report.rows);
    let mut out = String::from("{\n  \"platform_slug\": ");
    push_json_str(&mut out, report.platform.slug());
    out.push_str(",\n  \"platform_name\": ");
    push_json_str(&mut out, report.platform.display_name());
    out.push_str(",\n  \"target_triple\": ");
    push_json_str(&mut out, report.platform.target_triple());
    out.push_str(",\n  \"hardware\": ");
    push_hardware_json(&mut out, report.hardware.as_ref());
    out.push_str(",\n  \"coblang_version\": ");
    push_json_str(&mut out, &report.coblang_version);
    out.push_str(",\n  \"cobc_header\": ");
    push_json_str(&mut out, &report.cobc_header);
    out.push_str(",\n  \"gcobol_header\": ");
    push_json_str(&mut out, &report.gcobol_header);
    let _ignored = write!(
        out,
        ",\n  \"summary\": {{\"workload_count\":{},\"geomean_o2_vs_cobc\":",
        report.rows.len()
    );
    push_optional_geomean_json(&mut out, &gm.run_o2_cobc);
    let _ignored = write!(
        out,
        ",\"wins_o2_vs_cobc\":{},\"geomean_o3_vs_cobc\":",
        gm.run_o2_cobc.faster_count()
    );
    push_optional_geomean_json(&mut out, &gm.run_o3_cobc);
    let _ignored = write!(
        out,
        ",\"wins_o3_vs_cobc\":{},\"geomean_o2_vs_gcobol\":",
        gm.run_o3_cobc.faster_count()
    );
    push_optional_geomean_json(&mut out, &gm.run_o2_gcob);
    let _ignored = write!(
        out,
        ",\"wins_o2_vs_gcobol\":{},\"geomean_o3_vs_gcobol\":",
        gm.run_o2_gcob.faster_count()
    );
    push_optional_geomean_json(&mut out, &gm.run_o3_gcob);
    let _ignored = write!(
        out,
        ",\"wins_o3_vs_gcobol\":{}}}",
        gm.run_o3_gcob.faster_count()
    );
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
        if let Some(wasm_metrics) = &row.wasm {
            out.push_str(", \"wasm\": ");
            push_wasm_metrics_json(&mut out, wasm_metrics);
        }
        out.push('}');
    }
    out.push_str("\n  ]\n}\n");
    out
}
