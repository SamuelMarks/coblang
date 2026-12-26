//! Shared test helper functions `helpers_ext_2` for `bench_coverage`.

use super::*;

/// Exercises every `CoblangError::BenchmarkReportSchema` rejection branch in `parse_benchmark_report_json`.
///
/// # Errors
///
/// Returns [`CoblangError`] if a malformed JSON input unexpectedly succeeds.
pub(super) fn exercise_report_json_schema_errors() -> Result<()> {
    let valid_metrics = "{\"compile_median_us\":1,\"compile_stddev_us\":1,\"compile_peak_rss_bytes\":1,\"run_median_us\":1,\"run_stddev_us\":1,\"run_peak_rss_bytes\":1,\"binary_bytes\":1}";
    let cases = [
        "{bad",
        "[]",
        "{}",
        "{\"platform_slug\":1}",
        "{\"platform_slug\":\"nope\"}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":true}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":\"bad\"}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":-1}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":5000000000}}",
        "{\"platform_slug\":\"linux-x86_64\",\"hardware\":{\"os_version\":\"x\",\"cpu_model\":\"c\",\"logical_cores\":0,\"llvm_version\":\"20\",\"hyperfine_version\":\"2.0\"}}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":true}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[1]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"bad stem\"}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\"}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":true}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":{\"unavailable_reason\":1}}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":1,\"coblang_o3\":1}]}",
        "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{}}]}",
    ];
    for bad in cases {
        check(
            matches!(
                parse_benchmark_report_json("bad.json", bad),
                Err(CoblangError::BenchmarkReportSchema { .. })
            ),
            "malformed report json rejected",
        )?;
    }

    for miss_metric in [
        "compile_median_us",
        "compile_stddev_us",
        "compile_peak_rss_bytes",
        "run_median_us",
        "run_stddev_us",
        "run_peak_rss_bytes",
        "binary_bytes",
    ] {
        let broken = valid_metrics.replace(&format!("\"{miss_metric}\":1"), "\"x\":1");
        let doc = format!(
            "{{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{broken},\"coblang_o3\":{valid_metrics}}}]}}"
        );
        check(
            parse_benchmark_report_json("m.json", &doc).is_err(),
            "missing metric field rejected",
        )?;
    }
    for miss_hw in ["cpu_model", "llvm_version", "hyperfine_version"] {
        let hw_ok = "{\"os_version\":\"u\",\"cpu_model\":\"c\",\"logical_cores\":2,\"llvm_version\":\"20\",\"hyperfine_version\":\"2.0\"}";
        let broken_hw = hw_ok.replace(&format!("\"{miss_hw}\":"), "\"other\":");
        let doc = format!(
            "{{\"platform_slug\":\"linux-x86_64\",\"hardware\":{broken_hw},\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[]}}"
        );
        check(
            parse_benchmark_report_json("hw.json", &doc).is_err(),
            "missing hardware field rejected",
        )?;
    }
    for miss_root in ["coblang_version", "cobc_header", "gcobol_header"] {
        let base = "{\"platform_slug\":\"linux-x86_64\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[]}";
        let broken = base.replace(&format!("\"{miss_root}\":"), "\"other\":");
        check(
            parse_benchmark_report_json("r.json", &broken).is_err(),
            "missing root string field rejected",
        )?;
    }
    Ok(())
}

/// Exercises `validate_aligned_platform_reports`, `execute_merge_reports`, and `run_bench_cli` `merge-reports`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any alignment or merge test fails.
pub(super) fn exercise_alignment_and_merge_execution() -> Result<()> {
    check(
        matches!(
            validate_aligned_platform_reports(&[], &RequiredPlatformSet::empty()),
            Err(CoblangError::BenchmarkMatrixIncomplete { .. })
        ),
        "empty report list rejected",
    )?;

    let mut five_reports = Vec::new();
    for plat in BenchmarkHostPlatform::FIVE_CI_TARGETS.into_iter().rev() {
        five_reports.push(make_synthetic_report(
            plat,
            None,
            &["bench_01", "bench_02"],
            None,
        )?);
    }

    let sample_one = make_synthetic_report(
        BenchmarkHostPlatform::MacOsAarch64,
        None,
        &["bench_01", "bench_02"],
        None,
    )?;
    let dup = vec![sample_one.clone(), sample_one.clone()];
    check(
        matches!(
            validate_aligned_platform_reports(&dup, &RequiredPlatformSet::empty()),
            Err(CoblangError::BenchmarkMatrixIncomplete { .. })
        ),
        "duplicate platform rejected",
    )?;
    check(
        matches!(
            validate_aligned_platform_reports(
                five_reports.get(..2).unwrap_or(&[]),
                &RequiredPlatformSet::five_ci_targets()
            ),
            Err(CoblangError::BenchmarkMatrixIncomplete { .. })
        ),
        "missing required platform rejected",
    )?;

    let mismatch_rep = make_synthetic_report(
        BenchmarkHostPlatform::LinuxAarch64,
        None,
        &["bench_01"],
        None,
    )?;
    check(
        matches!(
            validate_aligned_platform_reports(
                &[sample_one, mismatch_rep],
                &RequiredPlatformSet::empty()
            ),
            Err(CoblangError::BenchmarkWorkloadSetMismatch { .. })
        ),
        "workload set mismatch rejected",
    )?;

    let aligned =
        validate_aligned_platform_reports(&five_reports, &RequiredPlatformSet::five_ci_targets())?;
    check(
        aligned.first().map(|r| r.platform) == Some(BenchmarkHostPlatform::MacOsAarch64)
            && aligned.last().map(|r| r.platform) == Some(BenchmarkHostPlatform::LinuxAarch64),
        "canonical 5-platform ordering",
    )?;

    exercise_merge_vfs_and_cli(&aligned)
}

/// Exercises `execute_merge_reports` VFS output files, write faults, and `run_bench_cli` exit codes.
///
/// # Arguments
///
/// * `aligned` - Canonical 5-platform report slice.
///
/// # Errors
///
/// Returns [`CoblangError`] if any merge VFS or CLI check fails.
pub(super) fn exercise_merge_vfs_and_cli(aligned: &[BenchmarkSuiteReport]) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    let mut report_paths = Vec::new();
    for rep in aligned {
        let p = PathBuf::from(format!("/in/{}.json", rep.platform.slug()));
        vfs.put_file(&p, render_benchmark_json(rep).as_bytes());
        report_paths.push(p);
    }

    let tag = ReleaseTagName::new("v0.1.0")?;
    let minimal_args = MergeReportsCliArgs {
        report_paths: report_paths.clone(),
        required_platforms: RequiredPlatformSet::five_ci_targets(),
        tag: tag.clone(),
        release_markdown_out: None,
        step_summary_out: None,
        combined_json_out: None,
    };
    let out_min: MergedBenchmarkOutput = execute_merge_reports(&minimal_args, &vfs)?;

    let full_args = MergeReportsCliArgs {
        report_paths,
        required_platforms: RequiredPlatformSet::five_ci_targets(),
        tag: ReleaseTagName::new("v0.2.0")?,
        release_markdown_out: Some(PathBuf::from("/out/REL.md")),
        step_summary_out: Some(PathBuf::from("/out/SUM.md")),
        combined_json_out: Some(PathBuf::from("/out/MATRIX.json")),
    };
    let out_full = execute_merge_reports(&full_args, &vfs)?;
    assert_value_traits(&out_min, &out_full)?;

    let matrix_raw = vfs.read_to_string(Path::new("/out/MATRIX.json"))?;
    let _parsed_matrix = coblang_xml_json::parse_json_document(&matrix_raw)?;
    let empty_matrix = render_combined_matrix_json(&tag, &[]);
    let _parsed_empty_matrix = coblang_xml_json::parse_json_document(&empty_matrix)?;
    let empty_sec = render_release_benchmark_section(&tag, &[]);
    check(
        out_full
            .release_markdown
            .contains("## Multi-Platform Compiler & Runtime Benchmarks (`v0.2.0`)")
            && out_full.release_markdown.contains("<details>")
            && empty_sec.contains("### Cross-Platform Executive Summary"),
        "release benchmark section contents",
    )?;

    for fault_path in [
        "/in/macos-aarch64.json",
        "/out/REL.md",
        "/out/SUM.md",
        "/out/MATRIX.json",
    ] {
        let ffs = InMemoryBenchmarkFs::new();
        for rep in aligned {
            let p = PathBuf::from(format!("/in/{}.json", rep.platform.slug()));
            ffs.put_file(&p, render_benchmark_json(rep).as_bytes());
        }
        ffs.inject_fault(Path::new(fault_path));
        check(
            execute_merge_reports(&full_args, &ffs).is_err(),
            "execute_merge_reports I/O fault",
        )?;
    }

    let env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    let runner = RecordedProcessRunner::new();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let ok_code = run_bench_cli(
        &cli_vec(&[
            "merge-reports",
            "--report",
            "/in/macos-aarch64.json",
            "--tag",
            "v0.1.0",
        ]),
        Path::new("/"),
        &env,
        &vfs,
        &runner,
        &mut stdout,
        &mut stderr,
    );
    let err_code = run_bench_cli(
        &cli_vec(&["merge-reports", "--report", "/missing.json"]),
        Path::new("/"),
        &env,
        &vfs,
        &runner,
        &mut stdout,
        &mut stderr,
    );
    check(
        ok_code == 0 && err_code == 1,
        "run_bench_cli merge-reports exit codes",
    )
}

/// Builds a synthetic [`WasmWorkloadMetrics`] value with customizable `-O2`/`-O3` medians and `-Oz` size.
///
/// # Arguments
///
/// * `o2_us` - WASM `-O2` JIT median execution duration in microseconds.
/// * `o3_jit_us` - WASM `-O3` JIT median execution duration in microseconds.
/// * `o3_aot_us` - WASM `-O3` `.cwasm` AOT median execution duration in microseconds.
/// * `oz_bytes` - WASM `-Oz` raw `.wasm` byte size.
pub(super) fn sample_wasm_metrics(
    o2_us: u64,
    o3_jit_us: u64,
    o3_aot_us: u64,
    oz_bytes: u64,
) -> WasmWorkloadMetrics {
    let mk_stats = |med: u64| SampleStats {
        median: Microseconds::from_raw(med),
        stddev: Microseconds::from_raw(500),
        peak_rss: ByteSize::from_raw(2_097_152),
    };
    WasmWorkloadMetrics {
        o2_jit: CompilerModeMetrics {
            compile: mk_stats(30_000),
            execution: mk_stats(o2_us),
            binary_size: ByteSize::from_raw(90_000),
        },
        o3_jit: CompilerModeMetrics {
            compile: mk_stats(40_000),
            execution: mk_stats(o3_jit_us),
            binary_size: ByteSize::from_raw(75_000),
        },
        o3_aot_execution: mk_stats(o3_aot_us),
        cwasm_aot_bytes: ByteSize::from_raw(140_000),
        oz_raw_bytes: ByteSize::from_raw(oz_bytes),
        oz_gzip_bytes: ByteSize::from_raw(oz_bytes / 2),
    }
}

/// Exercises `"wasm"` JSON deserialization `null` and schema error branches in `report_io.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if `parse_benchmark_report_json` or a downstream fallible operation fails.
pub(super) fn exercise_wasm_report_json_schema_errors() -> Result<()> {
    let vm = "{\"compile_median_us\":1,\"compile_stddev_us\":1,\"compile_peak_rss_bytes\":1,\"run_median_us\":1,\"run_stddev_us\":1,\"run_peak_rss_bytes\":1,\"binary_bytes\":1}";
    let null_doc = format!(
        "{{\"platform_slug\":\"wasm32-wasip1\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{vm},\"coblang_o3\":{vm},\"wasm\":null}}]}}"
    );
    let parsed_null = parse_benchmark_report_json("null_w.json", &null_doc)?;
    check(
        parsed_null.rows.first().is_some_and(|r| r.wasm.is_none()),
        "explicit wasm:null deserializes to None",
    )?;

    let full_wasm = format!(
        "{{\"o2_jit\":{vm},\"o3_jit\":{vm},\"o3_aot_median_us\":1,\"o3_aot_stddev_us\":1,\"o3_aot_peak_rss_bytes\":1,\"cwasm_bytes\":1,\"oz_raw_bytes\":1,\"oz_gzip_bytes\":1}}"
    );
    for bad_wasm in [
        String::from("true"),
        String::from("{}"),
        format!("{{\"o2_jit\":{vm}}}"),
        format!("{{\"o2_jit\":1,\"o3_jit\":{vm}}}"),
        format!("{{\"o2_jit\":{vm},\"o3_jit\":1}}"),
    ] {
        let doc = format!(
            "{{\"platform_slug\":\"wasm32-wasip1\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{vm},\"coblang_o3\":{vm},\"wasm\":{bad_wasm}}}]}}"
        );
        check(
            parse_benchmark_report_json("bw.json", &doc).is_err(),
            "bad wasm object rejected",
        )?;
    }
    for miss_key in [
        "o3_aot_median_us",
        "o3_aot_stddev_us",
        "o3_aot_peak_rss_bytes",
        "cwasm_bytes",
        "oz_raw_bytes",
        "oz_gzip_bytes",
    ] {
        let broken = full_wasm.replace(&format!("\"{miss_key}\":1"), "\"other\":1");
        let doc = format!(
            "{{\"platform_slug\":\"wasm32-wasip1\",\"coblang_version\":\"c\",\"cobc_header\":\"h\",\"gcobol_header\":\"g\",\"workloads\":[{{\"workload\":\"b1\",\"cobc\":null,\"gcobol\":null,\"coblang_o2\":{vm},\"coblang_o3\":{vm},\"wasm\":{broken}}}]}}"
        );
        check(
            parse_benchmark_report_json("mw.json", &doc).is_err(),
            "missing wasm u64 rejected",
        )?;
    }
    Ok(())
}

/// Exercises all branches in `verify_wasm_regression_ratchets`.
///
/// # Arguments
///
/// * `template` - Base [`BenchmarkCliArgs`] cloned for ratchet configurations.
///
/// # Errors
///
/// Returns `CoblangError` if `make_synthetic_report`, `try_new` or a downstream fallible operation fails.
pub(super) fn exercise_wasm_ratchet_branches(template: &BenchmarkCliArgs) -> Result<()> {
    let mut rep = make_synthetic_report(
        BenchmarkHostPlatform::LinuxX86_64,
        None,
        &["bench_01", "bench_02"],
        None,
    )?;
    if let Some(r0) = rep.rows.first_mut() {
        r0.wasm = Some(sample_wasm_metrics(20_000, 18_000, 15_000, 50_000));
    }
    let mut args = template.clone();
    args.wasm_o3_vs_o2_tolerance = Some(O3SlowdownTolerancePct::try_new(5.0)?);
    args.max_wasm_oz_bytes = Some(ByteSize::from_raw(60_000));
    verify_regression_ratchets(&args, &rep.rows)?;

    args.max_wasm_oz_bytes = Some(ByteSize::from_raw(40_000));
    check(
        verify_regression_ratchets(&args, &rep.rows).is_err(),
        "wasm-oz-bytes ceiling violation",
    )?;
    args.max_wasm_oz_bytes = None;

    if let Some(r0) = rep.rows.first_mut() {
        r0.wasm = Some(sample_wasm_metrics(20_000, 25_000, 15_000, 50_000));
    }
    check(
        verify_regression_ratchets(&args, &rep.rows).is_err(),
        "wasm-o3-jit-vs-o2 violation",
    )?;

    if let Some(r0) = rep.rows.first_mut() {
        r0.wasm = Some(sample_wasm_metrics(20_000, 18_000, 25_000, 50_000));
    }
    check(
        verify_regression_ratchets(&args, &rep.rows).is_err(),
        "wasm-o3-aot-vs-o2 violation",
    )
}

/// Seeds virtual `.wasm`, `.cwasm`, and `hyperfine` JSON artifacts under `work_stem_dir` for one WASM workload.
///
/// # Arguments
///
/// * `vfs` - Virtual filesystem to populate.
/// * `work_stem_dir` - Per-workload scratch directory (e.g. `"/work/w1"`).
pub(super) fn seed_wasm_workload_vfs(vfs: &InMemoryBenchmarkFs, work_stem_dir: &Path) {
    let o2 = work_stem_dir.join("slot_wasm_o2");
    let o3 = work_stem_dir.join("slot_wasm_o3");
    let oz = work_stem_dir.join("slot_wasm_oz");
    vfs.put_file(
        &o2.join("coblang_wasm_o2.wasm"),
        b"\0asm\x01\x00\x00\x00O2PAYLOAD",
    );
    vfs.put_file(&o2.join("compile_wasm_o2.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o2.join("run_wasm_o2_jit.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o3.join("coblang_wasm_o3.wasm"), b"\0asm\x01\x00\x00\x00O3");
    vfs.put_file(&o3.join("coblang_wasm_o3.cwasm"), b"CRANELIFT_CWASM");
    vfs.put_file(&o3.join("compile_wasm_o3.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o3.join("run_wasm_o3_jit.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&o3.join("run_wasm_o3_aot.json"), SAMPLE_HF_V2_JSON);
    vfs.put_file(&oz.join("coblang_wasm_oz.wasm"), b"\0asm\x01\x00\x00\x00OZ");
}

/// Exercises the 4 `stdout` parity mismatch error branches inside [`measure_wasm_workload`].
///
/// # Arguments
///
/// * `args` - Base [`BenchmarkCliArgs`] configuration.
/// * `vfs` - Pre-seeded [`InMemoryBenchmarkFs`].
/// * `runner` - Mock [`RecordedProcessRunner`].
///
/// # Errors
///
/// Returns [`CoblangError`] if any expected parity mismatch fails to trigger.
pub(super) fn exercise_wasm_workload_parity_errors(
    args: &BenchmarkCliArgs,
    vfs: &InMemoryBenchmarkFs,
    runner: &RecordedProcessRunner,
) -> Result<()> {
    let stem = WorkloadStem::new("w1")?;
    let wctx = WasmBenchContext {
        args,
        coblang_bin: Path::new("/bin/coblang"),
        wasmtime_bin: Path::new("/bin/wasmtime"),
        has_wasm_opt: false,
        hyperfine_bin: Path::new("/bin/hyperfine"),
        subproc_env: &[],
        fs: vfs,
        runner,
    };
    runner.clear();
    runner.push_ok(b"");
    runner.push_ok(b"WASM_OUT\n");
    check(
        matches!(
            measure_wasm_workload(
                &stem,
                "workload.cob",
                b"SRC",
                Some("NATIVE_OUT\n"),
                Path::new("/repo/work/w1"),
                &wctx
            ),
            Err(CoblangError::BenchmarkParityMismatch { .. })
        ),
        "WASM -O2 vs native parity mismatch",
    )?;

    for seq in [
        &[&b""[..], b"OK\n", b"", b"BAD_O3\n"][..],
        &[&b""[..], b"OK\n", b"", b"OK\n", b"", b"BAD_AOT\n"][..],
        &[
            &b""[..],
            b"OK\n",
            b"",
            b"OK\n",
            b"",
            b"OK\n",
            b"",
            b"BAD_OZ\n",
        ][..],
    ] {
        runner.clear();
        for out in seq {
            runner.push_ok(out);
        }
        check(
            matches!(
                measure_wasm_workload(
                    &stem,
                    "workload.cob",
                    b"SRC",
                    None,
                    Path::new("/repo/work/w1"),
                    &wctx
                ),
                Err(CoblangError::BenchmarkParityMismatch { .. })
            ),
            "WASM slot parity mismatch",
        )?;
    }
    Ok(())
}

/// Verifies `materialize_enterprise_suite` happy paths and per-file I/O error propagation.
///
/// # Arguments
///
/// * `small_loc` - Compact validated [`EnterpriseLocTarget`] used for fast virtual materialization.
///
/// # Errors
///
/// Returns `CoblangError` if `assert_value_traits` or a downstream fallible operation fails.
pub(super) fn exercise_enterprise_materialize_faults(small_loc: EnterpriseLocTarget) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::default();
    let mat_a = materialize_enterprise_suite(Path::new("/work/ent_a"), small_loc, &vfs)?;
    let mat_b = materialize_enterprise_suite(
        Path::new("/work/ent_b"),
        EnterpriseLocTarget::DEFAULT_250K,
        &vfs,
    )?;
    assert_value_traits(&mat_a, &mat_b)?;

    vfs.inject_fault(Path::new("/fail_ent"));
    check(
        materialize_enterprise_suite(Path::new("/fail_ent"), small_loc, &vfs).is_err(),
        "materialize_enterprise_suite create_dir_all error",
    )?;
    for fail_file in [
        "/work/fail_f/ent_leaf.cpy",
        "/work/fail_f/stress_01_250k_loc_copybook_batch.cob",
        "/work/fail_f/stress_02_multiprocess_isam_wal.cob",
        "/work/fail_f/stress_03_external_sort_spill.cob",
    ] {
        let f_vfs = InMemoryBenchmarkFs::default();
        f_vfs.inject_write_fault(Path::new(fail_file));
        check(
            materialize_enterprise_suite(Path::new("/work/fail_f"), small_loc, &f_vfs).is_err(),
            "materialize_enterprise_suite write_bytes error",
        )?;
    }
    Ok(())
}

/// Executes `run_benchmark_suite` under `--tier=enterprise` across all 3 stress workloads (measured + unavailable oracles) and companion write faults.
///
/// # Errors
///
/// Returns `CoblangError` if `sample_bench_args`, `run_benchmark_suite` or a downstream fallible operation fails.
pub(super) fn exercise_enterprise_suite_runner_and_markdown() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::default();
    for bin_name in ["coblang", "cobc", "gcobol", "hyperfine"] {
        vfs.add_executable(&format!("/bin/{bin_name}"));
    }
    for stem in [STRESS_01_STEM, STRESS_02_STEM, STRESS_03_STEM] {
        for (sub, exe, c_json, r_json) in [
            (
                CoblangOptSlot::O2.sandbox_subdir_name(),
                CoblangOptSlot::O2.exe_name(),
                CoblangOptSlot::O2.compile_json_name(),
                CoblangOptSlot::O2.run_json_name(),
            ),
            (
                CoblangOptSlot::O3.sandbox_subdir_name(),
                CoblangOptSlot::O3.exe_name(),
                CoblangOptSlot::O3.compile_json_name(),
                CoblangOptSlot::O3.run_json_name(),
            ),
            (
                GnuOracleKind::Cobc.sandbox_subdir_name(),
                GnuOracleKind::Cobc.exe_name(),
                GnuOracleKind::Cobc.compile_json_name(),
                GnuOracleKind::Cobc.run_json_name(),
            ),
            (
                GnuOracleKind::Gcobol.sandbox_subdir_name(),
                GnuOracleKind::Gcobol.exe_name(),
                GnuOracleKind::Gcobol.compile_json_name(),
                GnuOracleKind::Gcobol.run_json_name(),
            ),
        ] {
            let slot_dir = PathBuf::from(format!("/work/{stem}/{sub}"));
            vfs.put_file(&slot_dir.join(exe), b"ELF");
            vfs.put_file(&slot_dir.join(c_json), SAMPLE_HF_V2_JSON);
            vfs.put_file(&slot_dir.join(r_json), SAMPLE_HF_V2_JSON);
        }
    }

    let mut args = sample_bench_args()?;
    args.tier = BenchmarkSuiteTier::Enterprise;
    args.suite_filter = None;
    args.json_out = None;
    args.update_mode = TableUpdateMode::PrintOnly;
    args.cobc_mode = CompilerAvailabilityMode::Required;
    args.gcobol_mode = CompilerAvailabilityMode::Disabled;

    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let runner = RecordedProcessRunner::new();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"hyperfine 1.19.0\n");
    runner.push_ok(b"cobc (GnuCOBOL) 3.2.0\n");
    for _ in 0..3 {
        for _ in 0..3 {
            runner.push_ok(b"");
            runner.push_ok(b"STRESS_OK\n");
        }
        for _ in 0..6 {
            runner.push_ok(b"");
        }
    }
    let report = run_benchmark_suite(&args, &env, &vfs, &runner)?;
    check(
        report.rows.len() == 3
            && report
                .rendered_table
                .contains("Enterprise Stress Telemetry (`--tier=enterprise`)")
            && report.rendered_table.contains("LOC/s"),
        "enterprise suite report contains all 3 stress rows and LOC/s",
    )?;

    // Also cover `gcobol` Measured + `cobc` Unavailable branch in `render_enterprise_telemetry_markdown`.
    let mut swapped_rows = report.rows;
    for r in &mut swapped_rows {
        core::mem::swap(&mut r.cobc, &mut r.gcobol);
    }
    let alt_md = render_enterprise_telemetry_markdown(
        &swapped_rows,
        250_000,
        "cobc disabled",
        "gcobol 15.1.0",
    );
    check(
        alt_md.contains("N/A (disabled)"),
        "enterprise markdown covers cobc unavailable + gcobol measured",
    )?;

    // Cover companion file write error inside `stage_slot_sandbox`.
    let fail_comp_vfs = InMemoryBenchmarkFs::default();
    for bin_name in ["coblang", "hyperfine"] {
        fail_comp_vfs.add_executable(&format!("/bin/{bin_name}"));
    }
    fail_comp_vfs.inject_write_fault(Path::new(
        "/work/stress_01_250k_loc_copybook_batch/slot_coblang_o2/ent_leaf.cpy",
    ));
    let mut fail_args = args;
    fail_args.cobc_mode = CompilerAvailabilityMode::Disabled;
    fail_args.suite_filter = Some(String::from("stress_01"));
    let fail_runner = RecordedProcessRunner::new();
    fail_runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    fail_runner.push_ok(b"hyperfine 1.19.0\n");
    check(
        run_benchmark_suite(&fail_args, &env, &fail_comp_vfs, &fail_runner).is_err(),
        "companion copybook staging write error propagated",
    )
}

/// Seeds `vfs` with executables and slot artifacts for `/work/w1` companion and primary WASM tests.
///
/// # Arguments
///
/// * `vfs` - Target [`InMemoryBenchmarkFs`] to populate.
pub(super) fn seed_companion_and_primary_wasm_vfs(vfs: &InMemoryBenchmarkFs) {
    for bin in [
        "/bin/coblang",
        "/bin/coblang.exe",
        "/bin/cobc",
        "/bin/cobc.exe",
        "/bin/gcobol",
        "/bin/gcobol.exe",
        "/bin/hyperfine",
        "/bin/hyperfine.exe",
        "/bin/wasmtime",
        "/bin/wasmtime.exe",
    ] {
        vfs.add_executable(bin);
    }
    vfs.put_file(
        Path::new("/repo/suite/w1.cob"),
        b"IDENTIFICATION DIVISION.\nPROGRAM-ID. W1.\nSTOP RUN.\n",
    );
    seed_wasm_workload_vfs(vfs, Path::new("/work/w1"));
    for (slot_sub, exe, c_json, r_json) in [
        (
            CoblangOptSlot::O2.sandbox_subdir_name(),
            CoblangOptSlot::O2.exe_name(),
            CoblangOptSlot::O2.compile_json_name(),
            CoblangOptSlot::O2.run_json_name(),
        ),
        (
            CoblangOptSlot::O3.sandbox_subdir_name(),
            CoblangOptSlot::O3.exe_name(),
            CoblangOptSlot::O3.compile_json_name(),
            CoblangOptSlot::O3.run_json_name(),
        ),
        (
            GnuOracleKind::Cobc.sandbox_subdir_name(),
            GnuOracleKind::Cobc.exe_name(),
            GnuOracleKind::Cobc.compile_json_name(),
            GnuOracleKind::Cobc.run_json_name(),
        ),
        (
            GnuOracleKind::Gcobol.sandbox_subdir_name(),
            GnuOracleKind::Gcobol.exe_name(),
            GnuOracleKind::Gcobol.compile_json_name(),
            GnuOracleKind::Gcobol.run_json_name(),
        ),
    ] {
        let dir = PathBuf::from(format!("/work/w1/{slot_sub}"));
        vfs.put_file(&dir.join(exe), b"ELF");
        vfs.put_file(&dir.join(c_json), SAMPLE_HF_V2_JSON);
        vfs.put_file(&dir.join(r_json), SAMPLE_HF_V2_JSON);
    }
}
