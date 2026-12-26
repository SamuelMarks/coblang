//! Lossless RFC 8259 JSON report deserialization and multi-platform benchmark aggregation engine.

use std::collections::BTreeSet;

use coblang_common::{CoblangError, Result};
use coblang_xml_json::{JsonValue, escape_json_string_into, parse_json_document};

use crate::domain::{
    BenchmarkHostPlatform, BenchmarkSuiteReport, BenchmarkWorkloadRow, ByteSize,
    CompilerModeMetrics, MergeReportsCliArgs, Microseconds, OracleSlotState, ReleaseTagName,
    RequiredPlatformSet, RunnerHardwareMetadata, SampleStats, WasmWorkloadMetrics, WorkloadStem,
};
use crate::markdown::{
    BenchmarkTableMeta, render_benchmark_json, render_benchmark_table_with_meta,
    render_release_benchmark_section,
};
use crate::ports::BenchmarkFsPort;

/// Structured outcome produced by [`execute_merge_reports`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedBenchmarkOutput {
    /// Validated release tag header used for Markdown rendering.
    pub tag: ReleaseTagName,
    /// Canonicalized, workload-aligned per-platform benchmark reports.
    pub reports: Vec<BenchmarkSuiteReport>,
    /// Complete GitHub Release & CI `$GITHUB_STEP_SUMMARY` Markdown document.
    pub release_markdown: String,
}

/// Looks up `key` inside a [`JsonValue::Object`], returning `None` if missing or non-object.
///
/// # Arguments
///
/// * `obj` - Candidate JSON object value.
/// * `key` - Property name to retrieve.
fn get_field<'a>(obj: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    if let JsonValue::Object(entries) = obj {
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    } else {
        None
    }
}

/// Extracts a required string field `field` from `obj`.
///
/// # Arguments
///
/// * `obj` - Parent JSON object.
/// * `field` - Required JSON property name.
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if `field` is absent or not a JSON string.
fn require_str<'a>(obj: &'a JsonValue, field: &'static str, path_label: &str) -> Result<&'a str> {
    let Some(JsonValue::Str(s)) = get_field(obj, field) else {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field,
            message: format!("expected JSON string for `{field}`"),
        });
    };
    Ok(s.as_str())
}

/// Extracts a required unsigned 64-bit integer field `field` from `obj`.
///
/// # Arguments
///
/// * `obj` - Parent JSON object.
/// * `field` - Required JSON integer property name.
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if `field` is absent or not an unsigned integer.
fn require_u64(obj: &JsonValue, field: &'static str, path_label: &str) -> Result<u64> {
    let Some(JsonValue::Number(raw)) = get_field(obj, field) else {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field,
            message: format!("expected non-negative integer for `{field}`"),
        });
    };
    raw.parse::<u64>()
        .map_err(|_err| CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field,
            message: format!("invalid unsigned integer `{raw}` for `{field}`"),
        })
}

/// Parses optional `"hardware"` metadata (`null`, omitted, or object) from the root report JSON.
///
/// # Arguments
///
/// * `root` - Root JSON object.
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if `"hardware"` has an invalid type or invalid fields.
fn parse_optional_hardware(
    root: &JsonValue,
    path_label: &str,
) -> Result<Option<RunnerHardwareMetadata>> {
    match get_field(root, "hardware") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(hw_obj @ JsonValue::Object(_)) => {
            let os_version = require_str(hw_obj, "os_version", path_label)?;
            let cpu_model = require_str(hw_obj, "cpu_model", path_label)?;
            let cores_u64 = require_u64(hw_obj, "logical_cores", path_label)?;
            let Ok(cores_u32) = u32::try_from(cores_u64) else {
                return Err(CoblangError::BenchmarkReportSchema {
                    path: std::path::PathBuf::from(path_label),
                    field: "logical_cores",
                    message: format!("logical_cores `{cores_u64}` exceeds u32::MAX"),
                });
            };
            let llvm_version = require_str(hw_obj, "llvm_version", path_label)?;
            let hyperfine_version = require_str(hw_obj, "hyperfine_version", path_label)?;
            RunnerHardwareMetadata::try_new(
                os_version,
                cpu_model,
                cores_u32,
                llvm_version,
                hyperfine_version,
            )
            .map(Some)
            .map_err(|err| CoblangError::BenchmarkReportSchema {
                path: std::path::PathBuf::from(path_label),
                field: "hardware",
                message: err.to_string(),
            })
        }
        Some(
            JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::Str(_) | JsonValue::Array(_),
        ) => Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "hardware",
            message: String::from("expected object or null for `hardware`"),
        }),
    }
}

/// Parses a [`CompilerModeMetrics`] JSON object.
///
/// # Arguments
///
/// * `val` - Candidate JSON object representing compiler slot metrics.
/// * `field` - Parent slot field name (`"cobc"`, `"gcobol"`, `"coblang_o2"`, `"coblang_o3"`).
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if `val` is not an object or lacks integer fields.
fn parse_mode_metrics(
    val: &JsonValue,
    field: &'static str,
    path_label: &str,
) -> Result<CompilerModeMetrics> {
    if !matches!(val, JsonValue::Object(_)) {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field,
            message: format!("expected metrics object for `{field}`"),
        });
    }
    let compile_median = require_u64(val, "compile_median_us", path_label)?;
    let compile_stddev = require_u64(val, "compile_stddev_us", path_label)?;
    let compile_rss = require_u64(val, "compile_peak_rss_bytes", path_label)?;
    let run_median = require_u64(val, "run_median_us", path_label)?;
    let run_stddev = require_u64(val, "run_stddev_us", path_label)?;
    let run_rss = require_u64(val, "run_peak_rss_bytes", path_label)?;
    let binary_bytes = require_u64(val, "binary_bytes", path_label)?;
    Ok(CompilerModeMetrics {
        compile: SampleStats {
            median: Microseconds::from_raw(compile_median),
            stddev: Microseconds::from_raw(compile_stddev),
            peak_rss: ByteSize::from_raw(compile_rss),
        },
        execution: SampleStats {
            median: Microseconds::from_raw(run_median),
            stddev: Microseconds::from_raw(run_stddev),
            peak_rss: ByteSize::from_raw(run_rss),
        },
        binary_size: ByteSize::from_raw(binary_bytes),
    })
}

/// Parses an [`OracleSlotState`] JSON value (`null`, `{"unavailable_reason": ...}`, or metrics object).
///
/// # Arguments
///
/// * `parent` - Workload JSON object.
/// * `field` - Oracle slot property name (`"cobc"` or `"gcobol"`).
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if `field` is missing or malformed.
fn parse_oracle_slot(
    parent: &JsonValue,
    field: &'static str,
    path_label: &str,
) -> Result<OracleSlotState> {
    let Some(slot_val) = get_field(parent, field) else {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field,
            message: format!("missing oracle field `{field}`"),
        });
    };
    match slot_val {
        JsonValue::Null => Ok(OracleSlotState::Unavailable {
            reason: String::from("not installed"),
        }),
        JsonValue::Object(_) => {
            if let Some(reason_val) = get_field(slot_val, "unavailable_reason") {
                let JsonValue::Str(reason) = reason_val else {
                    return Err(CoblangError::BenchmarkReportSchema {
                        path: std::path::PathBuf::from(path_label),
                        field: "unavailable_reason",
                        message: String::from("expected string for `unavailable_reason`"),
                    });
                };
                Ok(OracleSlotState::Unavailable {
                    reason: reason.clone(),
                })
            } else {
                parse_mode_metrics(slot_val, field, path_label).map(OracleSlotState::Measured)
            }
        }
        JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::Str(_) | JsonValue::Array(_) => {
            Err(CoblangError::BenchmarkReportSchema {
                path: std::path::PathBuf::from(path_label),
                field,
                message: format!("expected object or null for `{field}`"),
            })
        }
    }
}

/// Parses a single [`BenchmarkWorkloadRow`] from an element of the `"workloads"` JSON array.
///
/// # Arguments
///
/// * `item` - JSON element from `"workloads"`.
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if any workload field is missing or invalid.
fn parse_workload_row(item: &JsonValue, path_label: &str) -> Result<BenchmarkWorkloadRow> {
    let raw_stem = require_str(item, "workload", path_label)?;
    let stem = WorkloadStem::new(raw_stem).map_err(|err| CoblangError::BenchmarkReportSchema {
        path: std::path::PathBuf::from(path_label),
        field: "workload",
        message: err.to_string(),
    })?;
    let cobc = parse_oracle_slot(item, "cobc", path_label)?;
    let gcobol = parse_oracle_slot(item, "gcobol", path_label)?;
    let Some(o2_val) = get_field(item, "coblang_o2") else {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "coblang_o2",
            message: String::from("missing `coblang_o2` metrics object"),
        });
    };
    let Some(o3_val) = get_field(item, "coblang_o3") else {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "coblang_o3",
            message: String::from("missing `coblang_o3` metrics object"),
        });
    };
    let coblang_o2 = parse_mode_metrics(o2_val, "coblang_o2", path_label)?;
    let coblang_o3 = parse_mode_metrics(o3_val, "coblang_o3", path_label)?;
    let wasm = parse_optional_wasm_metrics(item, path_label)?;
    Ok(BenchmarkWorkloadRow {
        stem,
        cobc,
        gcobol,
        coblang_o2,
        coblang_o3,
        wasm,
    })
}

/// Parses optional `"wasm"` WebAssembly JIT/AOT/size telemetry (`null`, omitted, or object) from a workload JSON item.
///
/// # Arguments
///
/// * `item` - Workload JSON object.
/// * `path_label` - Source file path label for [`CoblangError::BenchmarkReportSchema`].
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if `"wasm"` is malformed.
fn parse_optional_wasm_metrics(
    item: &JsonValue,
    path_label: &str,
) -> Result<Option<WasmWorkloadMetrics>> {
    match get_field(item, "wasm") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(w_obj @ JsonValue::Object(_)) => {
            let Some(o2_val) = get_field(w_obj, "o2_jit") else {
                return Err(CoblangError::BenchmarkReportSchema {
                    path: std::path::PathBuf::from(path_label),
                    field: "wasm",
                    message: String::from("missing `o2_jit` inside `wasm`"),
                });
            };
            let Some(o3_val) = get_field(w_obj, "o3_jit") else {
                return Err(CoblangError::BenchmarkReportSchema {
                    path: std::path::PathBuf::from(path_label),
                    field: "wasm",
                    message: String::from("missing `o3_jit` inside `wasm`"),
                });
            };
            let o2_jit = parse_mode_metrics(o2_val, "o2_jit", path_label)?;
            let o3_jit = parse_mode_metrics(o3_val, "o3_jit", path_label)?;
            let aot_med = require_u64(w_obj, "o3_aot_median_us", path_label)?;
            let aot_std = require_u64(w_obj, "o3_aot_stddev_us", path_label)?;
            let aot_rss = require_u64(w_obj, "o3_aot_peak_rss_bytes", path_label)?;
            let cwasm_bytes = require_u64(w_obj, "cwasm_bytes", path_label)?;
            let oz_raw_bytes = require_u64(w_obj, "oz_raw_bytes", path_label)?;
            let oz_gzip_bytes = require_u64(w_obj, "oz_gzip_bytes", path_label)?;
            Ok(Some(WasmWorkloadMetrics {
                o2_jit,
                o3_jit,
                o3_aot_execution: SampleStats {
                    median: Microseconds::from_raw(aot_med),
                    stddev: Microseconds::from_raw(aot_std),
                    peak_rss: ByteSize::from_raw(aot_rss),
                },
                cwasm_aot_bytes: ByteSize::from_raw(cwasm_bytes),
                oz_raw_bytes: ByteSize::from_raw(oz_raw_bytes),
                oz_gzip_bytes: ByteSize::from_raw(oz_gzip_bytes),
            }))
        }
        Some(
            JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::Str(_) | JsonValue::Array(_),
        ) => Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "wasm",
            message: String::from("expected object or null for `wasm`"),
        }),
    }
}

/// Deserializes a [`BenchmarkSuiteReport`] from RFC 8259 JSON produced by [`render_benchmark_json`].
///
/// # Arguments
///
/// * `path_label` - Source file path or label reported in [`CoblangError::BenchmarkReportSchema`].
/// * `raw_json` - Raw UTF-8 JSON document string.
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkReportSchema`] if JSON syntax or schema validation fails.
pub fn parse_benchmark_report_json(
    path_label: &str,
    raw_json: &str,
) -> Result<BenchmarkSuiteReport> {
    let root =
        parse_json_document(raw_json).map_err(|err| CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "root",
            message: err.to_string(),
        })?;
    if !matches!(root, JsonValue::Object(_)) {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "root",
            message: String::from("root JSON value must be an object"),
        });
    }
    let slug = require_str(&root, "platform_slug", path_label)?;
    let platform = BenchmarkHostPlatform::parse_token(slug).map_err(|_err| {
        CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "platform_slug",
            message: format!("unrecognized platform_slug `{slug}`"),
        }
    })?;
    let hardware = parse_optional_hardware(&root, path_label)?;
    let coblang_version = require_str(&root, "coblang_version", path_label)?.to_owned();
    let cobc_header = require_str(&root, "cobc_header", path_label)?.to_owned();
    let gcobol_header = require_str(&root, "gcobol_header", path_label)?.to_owned();

    let Some(JsonValue::Array(items)) = get_field(&root, "workloads") else {
        return Err(CoblangError::BenchmarkReportSchema {
            path: std::path::PathBuf::from(path_label),
            field: "workloads",
            message: String::from("expected JSON array for `workloads`"),
        });
    };
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        rows.push(parse_workload_row(item, path_label)?);
    }

    let meta = BenchmarkTableMeta {
        platform,
        coblang_version: &coblang_version,
        cobc_header: &cobc_header,
        gcobol_header: &gcobol_header,
    };
    let rendered_table = render_benchmark_table_with_meta(&rows, &meta);
    Ok(BenchmarkSuiteReport {
        platform,
        hardware,
        coblang_version,
        cobc_header,
        gcobol_header,
        rows,
        rendered_table,
    })
}

/// Validates platform completeness, uniqueness, and workload-stem alignment across `reports`,
/// returning a canonically ordered [`Vec<BenchmarkSuiteReport>`].
///
/// # Arguments
///
/// * `reports` - Unordered slice of parsed platform reports.
/// * `required` - Set of platforms that must be present (`RequiredPlatformSet::empty()` allows any non-empty unique set).
///
/// # Errors
///
/// Returns [`CoblangError::BenchmarkMatrixIncomplete`] if `reports` is empty, contains duplicate
/// platforms, or omits any required platform; returns [`CoblangError::BenchmarkWorkloadSetMismatch`]
/// if workload stems differ across platforms.
pub fn validate_aligned_platform_reports(
    reports: &[BenchmarkSuiteReport],
    required: &RequiredPlatformSet,
) -> Result<Vec<BenchmarkSuiteReport>> {
    let provided_str = reports
        .iter()
        .map(|r| r.platform.slug())
        .collect::<Vec<_>>()
        .join(", ");

    let mut sorted = reports.to_vec();
    sorted.sort_by_key(|rep| rep.platform);

    let Some((first, rest)) = sorted.split_first() else {
        return Err(CoblangError::BenchmarkMatrixIncomplete {
            missing_platforms: String::from("at least one report"),
            provided_platforms: provided_str,
        });
    };

    let mut seen = BTreeSet::new();
    let mut duplicates = Vec::new();
    for rep in &sorted {
        if !seen.insert(rep.platform) {
            duplicates.push(format!("duplicate:{}", rep.platform.slug()));
        }
    }
    if !duplicates.is_empty() {
        return Err(CoblangError::BenchmarkMatrixIncomplete {
            missing_platforms: duplicates.join(", "),
            provided_platforms: provided_str,
        });
    }

    let missing: Vec<&str> = required
        .platforms()
        .iter()
        .filter(|req| !seen.contains(req))
        .map(|req| req.slug())
        .collect();
    if !missing.is_empty() {
        return Err(CoblangError::BenchmarkMatrixIncomplete {
            missing_platforms: missing.join(", "),
            provided_platforms: provided_str,
        });
    }

    let expected_vec: Vec<&str> = first.rows.iter().map(|r| r.stem.as_str()).collect();
    for other in rest {
        let actual_vec: Vec<&str> = other.rows.iter().map(|r| r.stem.as_str()).collect();
        if actual_vec != expected_vec {
            return Err(CoblangError::BenchmarkWorkloadSetMismatch {
                platform: other.platform.slug().to_owned(),
                expected_stems: expected_vec.join(", "),
                actual_stems: actual_vec.join(", "),
            });
        }
    }

    Ok(sorted)
}

/// Renders a combined multi-platform RFC 8259 JSON bundle containing `tag` and all `reports`.
///
/// # Arguments
///
/// * `tag` - Validated release tag name.
/// * `reports` - Canonicalized per-platform [`BenchmarkSuiteReport`] slice.
#[must_use]
pub fn render_combined_matrix_json(
    tag: &ReleaseTagName,
    reports: &[BenchmarkSuiteReport],
) -> String {
    let mut out = String::from("{\n  \"tag\": ");
    escape_json_string_into(&mut out, tag.as_str());
    out.push_str(",\n  \"platforms\": [\n");
    for (idx, rep) in reports.iter().enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str(render_benchmark_json(rep).trim_end());
    }
    out.push_str("\n  ]\n}\n");
    out
}

/// Loads, validates, aligns, and renders multi-platform benchmark reports according to `args`.
///
/// # Arguments
///
/// * `args` - Validated [`MergeReportsCliArgs`].
/// * `fs` - [`BenchmarkFsPort`] filesystem adapter.
///
/// # Errors
///
/// Returns [`CoblangError`] if reading or parsing any report fails, platform/workload validation
/// fails, or writing an output artifact fails.
pub fn execute_merge_reports(
    args: &MergeReportsCliArgs,
    fs: &dyn BenchmarkFsPort,
) -> Result<MergedBenchmarkOutput> {
    let mut parsed = Vec::with_capacity(args.report_paths.len());
    for path in &args.report_paths {
        let raw = fs.read_to_string(path)?;
        let report = parse_benchmark_report_json(&path.display().to_string(), &raw)?;
        parsed.push(report);
    }

    let aligned = validate_aligned_platform_reports(&parsed, &args.required_platforms)?;
    let release_markdown = render_release_benchmark_section(&args.tag, &aligned);

    if let Some(rel_out) = &args.release_markdown_out {
        fs.write_bytes(rel_out, release_markdown.as_bytes())?;
    }
    if let Some(summary_out) = &args.step_summary_out {
        fs.write_bytes(summary_out, release_markdown.as_bytes())?;
    }
    if let Some(json_out) = &args.combined_json_out {
        let combined = render_combined_matrix_json(&args.tag, &aligned);
        fs.write_bytes(json_out, combined.as_bytes())?;
    }

    Ok(MergedBenchmarkOutput {
        tag: args.tag.clone(),
        reports: aligned,
        release_markdown,
    })
}
