//! Split test slice `probes_and_mock_compilers` for `bench_coverage`.

use super::*;

/// Tests all domain newtypes, smart constructors, formatters, and enums in `domain.rs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn domain_types_and_formatters_cover_all_branches() -> Result<()> {
    let w0 = WarmupCount::new(0)?;
    let w_def = WarmupCount::DEFAULT;
    check(
        w0.get() == 0 && w_def.get() == 2 && WarmupCount::parse_str("5")?.get() == 5,
        "warmup valid",
    )?;
    assert_value_traits(&w0, &w_def)?;
    check(
        WarmupCount::new(MAX_WARMUP_RUNS + 1).is_err()
            && WarmupCount::parse_str("bad").is_err()
            && WarmupCount::parse_str("9999").is_err(),
        "warmup invalid",
    )?;

    let r1 = MeasuredRunCount::new(1)?;
    let r_def = MeasuredRunCount::DEFAULT;
    check(
        r1.get() == 1 && r_def.get() == 7 && MeasuredRunCount::parse_str("3")?.get() == 3,
        "runs valid",
    )?;
    assert_value_traits(&r1, &r_def)?;
    check(
        MeasuredRunCount::new(0).is_err()
            && MeasuredRunCount::new(MAX_MEASURED_RUNS + 1).is_err()
            && MeasuredRunCount::parse_str("bad").is_err()
            && MeasuredRunCount::parse_str("0").is_err(),
        "runs invalid",
    )?;

    let t_min = BenchmarkTimeoutMs::new(MIN_TIMEOUT_MS)?;
    let t_def = BenchmarkTimeoutMs::TWO_MINUTES;
    check(
        t_min.get() == MIN_TIMEOUT_MS
            && BenchmarkTimeoutMs::TEN_SECONDS.get() == 10_000
            && t_def.get() == 120_000
            && BenchmarkTimeoutMs::parse_str("500")?.get() == 500
            && t_min.for_hyperfine_batch(w0, r1).get() == MIN_TIMEOUT_MS
            && t_def.for_hyperfine_batch(w_def, r_def).get() == MAX_TIMEOUT_MS,
        "timeout valid",
    )?;
    assert_value_traits(&t_min, &t_def)?;
    check(
        BenchmarkTimeoutMs::new(0).is_err()
            && BenchmarkTimeoutMs::new(MIN_TIMEOUT_MS - 1).is_err()
            && BenchmarkTimeoutMs::new(MAX_TIMEOUT_MS + 1).is_err()
            && BenchmarkTimeoutMs::parse_str("nope").is_err()
            && BenchmarkTimeoutMs::parse_str("10").is_err(),
        "timeout invalid",
    )?;

    exercise_units_and_enums()
}

/// Tests `parse_scaled_u64` and `parse_hyperfine_json` across v1, v2, and invalid inputs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn hyperfine_json_parser_covers_all_branches() -> Result<()> {
    for bad in ["", "   ", "-1.0", "1eX", ".", "+.", "12a.3", "1.2b"] {
        check(
            parse_scaled_u64(bad, 6, "ctx").is_err(),
            "invalid scaled decimal rejected",
        )?;
    }
    check(
        parse_scaled_u64("0", 0, "c")? == 0
            && parse_scaled_u64("+1.5", 6, "c")? == 1_500_000
            && parse_scaled_u64(".5", 6, "c")? == 500_000
            && parse_scaled_u64("5.", 6, "c")? == 5_000_000
            && parse_scaled_u64("0.0100306", 6, "c")? == 10_031
            && parse_scaled_u64("0.0100302", 6, "c")? == 10_030
            && parse_scaled_u64("1.987", 0, "c")? == 2
            && parse_scaled_u64("4.8e-5", 6, "c")? == 48
            && parse_scaled_u64("1.2E+2", 0, "c")? == 120
            && parse_scaled_u64("9999999999999999999999999999", 6, "c")? == u64::MAX,
        "scaled decimal rounding and saturation",
    )?;

    for bad_json in [
        "not json",
        "[]",
        "{}",
        r#"{"results": 1}"#,
        r#"{"results": []}"#,
        r#"{"results": [123]}"#,
        r#"{"results": [{"summary": 1}]}"#,
        r#"{"results": [{"summary": {}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": "x"}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": -1}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": true}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": "s"}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": []}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": {}}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1, "stddev": -1}}}]}"#,
        r#"{"results": [{"summary": {"time_wall_clock": {"median": 0.1}, "memory_peak_resident": {"median": -1}}}]}"#,
        r#"{"results": [{}]}"#,
        r#"{"results": [{"median": -1}]}"#,
        r#"{"results": [{"median": 0.1, "stddev": -1}]}"#,
        r#"{"results": [{"median": 0.1, "memory_bytes": -1}]}"#,
    ] {
        check(
            parse_hyperfine_json("hf.json", bad_json).is_err(),
            "malformed hyperfine json rejected",
        )?;
    }

    let v2 = parse_hyperfine_json("v2", std::str::from_utf8(SAMPLE_HF_V2_JSON).unwrap_or(""))?;
    let v2_nomem = parse_hyperfine_json(
        "v2n",
        r#"{"results":[{"summary":{"time_wall_clock":{"median":0.010,"stddev":null}}}]}"#,
    )?;
    let v1 = parse_hyperfine_json(
        "v1",
        r#"{"results":[{"median":0.050,"stddev":null,"memory_bytes":1048576}]}"#,
    )?;
    assert_value_traits(&v2, &v2_nomem)?;
    check(
        v2.median.as_u64() == 20_000
            && v2.stddev.as_u64() == 1_000
            && v2.peak_rss.as_u64() == 3_145_728
            && v2_nomem.peak_rss.as_u64() == 0
            && v1.median.as_u64() == 50_000
            && v1.peak_rss.as_u64() == 1_048_576,
        "hyperfine v1 and v2 valid",
    )
}

/// Tests `render_benchmark_table`, `upsert_benchmark_table_in_markdown`, and `render_benchmark_json`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn markdown_and_json_renderers_cover_all_branches() -> Result<()> {
    let stats_a = SampleStats {
        median: Microseconds::from_raw(20_000),
        stddev: Microseconds::from_raw(1_000),
        peak_rss: ByteSize::from_raw(2_097_152),
    };
    let mode_a = CompilerModeMetrics {
        compile: stats_a,
        execution: stats_a,
        binary_size: ByteSize::from_raw(65_536),
    };
    let mut mode_b = mode_a;
    mode_b.binary_size = ByteSize::from_raw(131_072);
    assert_value_traits(&mode_a, &mode_b)?;

    let meas = OracleSlotState::Measured(mode_a);
    let unav = OracleSlotState::Unavailable {
        reason: String::from("not installed"),
    };
    assert_value_traits(&meas, &unav)?;

    let row_both = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("bench_01_both")?,
        cobc: meas.clone(),
        gcobol: meas,
        coblang_o2: mode_a,
        coblang_o3: mode_b,
        wasm: None,
    };
    let row_none = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("02_none")?,
        cobc: unav.clone(),
        gcobol: unav,
        coblang_o2: mode_a,
        coblang_o3: mode_a,
        wasm: None,
    };
    assert_value_traits(&row_both, &row_none)?;

    let empty_tbl = render_benchmark_table(&[], "cobc N/A", "gcobol N/A");
    let full_tbl = render_benchmark_table(
        &[row_both.clone(), row_none.clone()],
        "cobc 3.2.0",
        "gcobol 16.0",
    );
    check(
        empty_tbl.contains("| **N/A** | **N/A** |")
            && full_tbl.contains("`01_both`")
            && full_tbl.contains("`02_none`")
            && full_tbl.contains("N/A (not installed)"),
        "table rendering combinations",
    )?;

    check(
        upsert_benchmark_table_in_markdown("m.md", "no markers", "| t |").is_err()
            && upsert_benchmark_table_in_markdown("m.md", BENCHMARK_TABLE_START, "| t |").is_err()
            && upsert_benchmark_table_in_markdown(
                "m.md",
                &format!("{BENCHMARK_TABLE_END}\n{BENCHMARK_TABLE_START}"),
                "| t |",
            )
            .is_err(),
        "markdown marker errors",
    )?;

    let md_src = format!(
        "# H\nInline `{BENCHMARK_TABLE_START}` ok.\n{BENCHMARK_TABLE_START}\nold\n{BENCHMARK_TABLE_END}\nFooter\n"
    );
    let md_new = upsert_benchmark_table_in_markdown("m.md", &md_src, "| Col |")?;
    check(
        md_new.contains("Inline `<!-- BENCHMARK_TABLE_START -->` ok.")
            && md_new.contains("| Col |")
            && !md_new.contains("old")
            && md_new.ends_with("Footer\n"),
        "surgical marker replacement",
    )?;

    exercise_meta_multi_platform_and_json_export(row_both, row_none, full_tbl)
}

/// Tests `parse_benchmark_cli` and helper functions across all valid and invalid flag combinations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn cli_parser_and_quoting_helpers_cover_all_branches() -> Result<()> {
    let cwd = Path::new("/repo");
    for help_tok in ["-h", "--help", "help"] {
        check(
            parse_benchmark_cli(&cli_vec(&[help_tok]), cwd)? == BenchmarkCliCommand::Help,
            "help flags",
        )?;
    }

    let def_cmd = parse_benchmark_cli(&[], cwd)?;
    let full_cmd = parse_benchmark_cli(
        &cli_vec(&[
            "--suite-dir",
            "rel_suite",
            "--markdown-out",
            "/abs/BENCH.md",
            "--json-out",
            "out.json",
            "--work-dir",
            "/abs/work",
            "--warmup",
            "1",
            "--runs",
            "3",
            "--filter",
            "01",
            "--timeout-ms",
            "500",
            "--coblang-bin",
            "/bin/coblang",
            "--cobc-bin",
            "bin/cobc",
            "--gcobol-bin",
            "/bin/gcobol",
            "--hyperfine-bin",
            "/bin/hyperfine",
            "--rt-lib-dir",
            "/lib/rt",
            "--cobc-mode",
            "required",
            "--gcobol-mode",
            "disabled",
            "--platform",
            "linux-x86_64",
            "--update-mode",
            "print-only",
            "--max-workload-ratio",
            "1.0",
            "--max-geomean-ratio",
            "0.98",
            "--max-total-ratio",
            "0.95",
            "--require-o3-not-slower-than-o2-pct",
            "5.0",
        ]),
        cwd,
    )?;
    assert_value_traits(&def_cmd, &full_cmd)?;
    assert_value_traits(&BenchmarkCliCommand::Help, &def_cmd)?;
    check(
        bench_usage_text().contains("--gcobol-mode")
            && bench_usage_text().contains("--platform")
            && bench_usage_text().contains("--max-geomean-ratio"),
        "usage banner text",
    )?;

    for bad in [
        &["--unknown"][..],
        &["--suite-dir"],
        &["--suite-dir", "  "],
        &["--markdown-out", ""],
        &["--json-out", ""],
        &["--work-dir", ""],
        &["--warmup", "bad"],
        &["--runs", "0"],
        &["--filter", ""],
        &["--timeout-ms", "1"],
        &["--coblang-bin", ""],
        &["--cobc-bin", ""],
        &["--gcobol-bin", ""],
        &["--hyperfine-bin", ""],
        &["--rt-lib-dir", ""],
        &["--cobc-mode", "bad"],
        &["--gcobol-mode", "bad"],
        &["--platform", "bad"],
        &["--update-mode", "bad"],
        &["--max-workload-ratio", "bad"],
        &["--max-workload-ratio", "0.0"],
        &["--max-geomean-ratio", "bad"],
        &["--max-geomean-ratio", "0.0"],
        &["--max-total-ratio", "bad"],
        &["--max-total-ratio", "-1.0"],
        &["--require-o3-not-slower-than-o2-pct", "bad"],
        &["--require-o3-not-slower-than-o2-pct", "-0.5"],
    ] {
        check(
            parse_benchmark_cli(&cli_vec(bad), cwd).is_err(),
            "invalid cli flag rejected",
        )?;
    }

    exercise_quoting_and_version_banners()
}

/// Tests prerequisite discovery, `--version` calibration, and availability modes in `run_benchmark_suite`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn runner_discovery_and_oracle_modes_cover_all_branches() -> Result<()> {
    let env = ToolSearchEnv::from_raw_parts(
        Some(PathBuf::from("/sib/coblang-bench")),
        Some(OsStr::new("/bin")),
        vec![(String::from("PATH"), String::from("/bin"))],
    );
    let empty_env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    assert_value_traits(&env, &empty_env)?;
    check(
        env.get_env("PATH") == Some("/bin") && empty_env.get_env("MISSING").is_none(),
        "env lookup",
    )?;

    let args = sample_bench_args()?;
    let empty_fs = InMemoryBenchmarkFs::new();
    let runner = RecordedProcessRunner::new();

    // Missing markdown & invalid markers in UpdateInPlace and CheckSynchronized
    check(
        run_benchmark_suite(&args, &env, &empty_fs, &runner).is_err(),
        "missing markdown fails",
    )?;
    let mut check_args = args.clone();
    check_args.update_mode = TableUpdateMode::CheckSynchronized;
    check(
        run_benchmark_suite(&check_args, &env, &empty_fs, &runner).is_err(),
        "check mode missing markdown fails",
    )?;
    empty_fs.put_file(Path::new("/repo/BENCHMARKS.md"), b"no markers");
    check(
        run_benchmark_suite(&args, &env, &empty_fs, &runner).is_err()
            && run_benchmark_suite(&check_args, &env, &empty_fs, &runner).is_err(),
        "invalid markers fail early",
    )?;

    // Workdir fault, missing coblang, missing hyperfine, explicit binary hit/miss, sibling hit
    let md_ok = format!("{BENCHMARK_TABLE_START}\n{BENCHMARK_TABLE_END}");
    empty_fs.put_file(Path::new("/repo/BENCHMARKS.md"), md_ok.as_bytes());
    empty_fs.inject_fault(Path::new("/work"));
    check(
        run_benchmark_suite(&args, &env, &empty_fs, &runner).is_err(),
        "work_dir create fault",
    )?;

    let fs2 = InMemoryBenchmarkFs::new();
    fs2.put_file(Path::new("/repo/BENCHMARKS.md"), md_ok.as_bytes());
    check(
        run_benchmark_suite(&args, &empty_env, &fs2, &runner).is_err(),
        "missing coblang",
    )?;
    fs2.add_executable("/sib/coblang");
    check(
        run_benchmark_suite(&args, &env, &fs2, &runner).is_err(),
        "sibling coblang found, missing hyperfine",
    )?;
    let mut bad_exp = args.clone();
    bad_exp.coblang_bin = Some(PathBuf::from("/nope/coblang"));
    check(
        run_benchmark_suite(&bad_exp, &env, &fs2, &runner).is_err(),
        "explicit missing coblang rejected",
    )?;

    exercise_version_and_oracle_mode_branches(&args, &env, &md_ok)
}

/// Tests workload staging faults, subprocess failures, parity mismatches, `hyperfine` errors, and green runs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn runner_workload_faults_parity_and_modes_cover_all_branches() -> Result<()> {
    let env = ToolSearchEnv::from_raw_parts(
        None,
        Some(OsStr::new("/bin")),
        vec![
            (String::from("PATH"), String::from("/bin")),
            (String::from("COBLANG_RT_LIB_DIR"), String::from("/rt_env")),
        ],
    );
    let base = sample_bench_args()?;
    let runner = RecordedProcessRunner::new();

    // Suite directory fault & invalid workload stem
    let bad_suite_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&bad_suite_fs);
    bad_suite_fs.inject_fault(Path::new("/repo/suite"));
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    check(
        run_benchmark_suite(&base, &env, &bad_suite_fs, &runner).is_err(),
        "suite_dir list fault",
    )?;

    let bad_stem_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&bad_stem_fs);
    bad_stem_fs.put_file(Path::new("/repo/suite/bad stem.cob"), b"X");
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    check(
        run_benchmark_suite(&base, &env, &bad_stem_fs, &runner).is_err(),
        "invalid stem filename rejected",
    )?;

    // Staging faults: sandbox mkdir, source read, o2/o3/cobc/gcobol slot staging, missing compiled binary
    for (fault_target, pre_oks) in [
        ("/work/bench_01", 3_usize),
        ("/repo/suite/bench_01.cob", 3),
        ("/work/bench_01/slot_coblang_o2", 3),
        ("/work/bench_01/slot_coblang_o2/workload.cob", 3),
        ("/work/bench_01/slot_coblang_o3", 5),
        ("/work/bench_01/slot_cobc", 7),
        ("/work/bench_01/slot_gcobol", 9),
    ] {
        let ffs = InMemoryBenchmarkFs::new();
        seed_four_way_vfs(&ffs);
        ffs.inject_fault(Path::new(fault_target));
        runner.push_ok(b"coblang 0.0.2\n");
        runner.push_ok(b"cobc 3.2.0\n");
        runner.push_ok(b"gcobol 16.0.0\n");
        for _ in 3..pre_oks {
            runner.push_ok(b"OK\n");
        }
        check(
            run_benchmark_suite(&base, &env, &ffs, &runner).is_err(),
            "staging fault",
        )?;
    }

    let miss_exe_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&miss_exe_fs);
    miss_exe_fs.inject_fault(
        &Path::new("/work/bench_01/slot_coblang_o2").join(CoblangOptSlot::O2.exe_name()),
    );
    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"cobc 3.2.0\n");
    runner.push_ok(b"gcobol 16.0.0\n");
    runner.push_ok(b"");
    check(
        run_benchmark_suite(&base, &env, &miss_exe_fs, &runner).is_err(),
        "missing compiled exe",
    )?;

    exercise_probe_and_hyperfine_failures(&base, &env)?;
    exercise_successful_update_check_and_print_modes(&base, &env)
}

/// Exercises `StdBenchmarkFs`, `StdBenchmarkProcessRunner`, `drain_bounded_pipe`, and `coblang-bench` binary.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn real_os_ports_and_binary_entrypoint_cover_all_branches() -> Result<()> {
    check(
        drain_bounded_pipe::<&[u8]>(None).is_empty()
            && drain_bounded_pipe(Some(&b"abc"[..])) == b"abc",
        "drain_bounded_pipe None and Some",
    )?;

    let std_fs = StdBenchmarkFs;
    let std_proc = StdBenchmarkProcessRunner;
    assert_value_traits(
        &ExecutablePresence::Executable,
        &ExecutablePresence::MissingOrNonExecutable,
    )?;
    assert_value_traits(
        &ProcessTimeoutState::CompletedWithinLimit,
        &ProcessTimeoutState::TimedOut,
    )?;
    assert_unit_struct_traits(&std_fs)?;
    assert_unit_struct_traits(&std_proc)?;

    let tmp = std::env::temp_dir().join(format!("coblang_bench_cov_{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    std_fs.create_dir_all(&tmp)?;

    let cob_a = tmp.join("b02.cbl");
    let cob_b = tmp.join("b01.cob");
    let txt_f = tmp.join("notes.txt");
    std_fs.write_bytes(&cob_a, b"A")?;
    std_fs.write_bytes(&cob_b, b"B")?;
    std_fs.write_bytes(&txt_f, b"hello")?;
    check(
        std_fs.read_bytes(&txt_f)? == b"hello"
            && std_fs.read_to_string(&txt_f)? == "hello"
            && std_fs.read_bytes(&tmp.join("missing")).is_err()
            && std_fs.read_to_string(&tmp.join("missing")).is_err()
            && std_fs.write_bytes(&tmp, b"dir").is_err()
            && std_fs.create_dir_all(&txt_f.join("sub")).is_err(),
        "StdBenchmarkFs read/write/mkdir success and error branches",
    )?;

    let exe_probe = tmp.join("probe.cmd");
    std_fs.write_bytes(&exe_probe, b"@echo off\r\n")?;
    set_unix_mode(&txt_f, 0o644)?;
    set_unix_mode(&exe_probe, 0o755)?;
    check(
        std_fs.check_executable(&tmp.join("missing")) == ExecutablePresence::MissingOrNonExecutable
            && std_fs.check_executable(&tmp) == ExecutablePresence::MissingOrNonExecutable
            && std_fs.check_executable(&txt_f) == ExecutablePresence::MissingOrNonExecutable
            && std_fs.check_executable(&exe_probe) == ExecutablePresence::Executable,
        "StdBenchmarkFs check_executable cases",
    )?;

    let listed = std_fs.list_cob_files_sorted(&tmp)?;
    check(
        listed == vec![cob_b, cob_a] && std_fs.list_cob_files_sorted(&tmp.join("missing")).is_err(),
        "StdBenchmarkFs list_cob_files_sorted",
    )?;

    exercise_real_process_runner_and_binary(std_proc, &tmp)?;
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Tests `SpeedupRatioCeiling`, `O3SlowdownTolerancePct`, `verify_regression_ratchets`, and mock `cobc`/`gcobol`/`hyperfine` binaries.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn regression_ratchets_and_mock_gnu_executables_cover_all_branches() -> Result<()> {
    let hi_us = Microseconds::from_raw((1_u64 << 33) + 500);
    check(
        Microseconds::from_raw(100).ratio_over(Microseconds::ZERO) > 99.0
            && hi_us.ratio_over(hi_us) > 0.999
            && parse_ratio_ceiling_str("1.25", "--max-workload-ratio")?.get() > 1.2
            && parse_ratio_ceiling_str("nope", "--max-workload-ratio").is_err()
            && parse_ratio_ceiling_str("0.0", "--max-workload-ratio").is_err(),
        "Microseconds::ratio_over and parse_ratio_ceiling_str",
    )?;

    let tol0 = O3SlowdownTolerancePct::try_new(0.0)?;
    let tol5 = O3SlowdownTolerancePct::parse_str("5.0")?;
    assert_value_traits(&tol0, &tol5)?;
    check(
        tol5.ceiling().get() > 1.04
            && O3SlowdownTolerancePct::try_new(-0.1).is_err()
            && O3SlowdownTolerancePct::try_new(f64::NAN).is_err()
            && O3SlowdownTolerancePct::try_new(f64::INFINITY).is_err()
            && O3SlowdownTolerancePct::parse_str("bad").is_err(),
        "O3SlowdownTolerancePct validation",
    )?;

    exercise_ratchet_ceiling_matrix(tol5)?;
    exercise_mock_gnu_binaries_auto_and_required()
}

/// Exercises Windows MSVC `PATHEXT` binary resolution, `.exe` slot naming, and MSVC SDK environment forwarding.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn windows_msvc_ports_domain_and_env_forwarding_branches() -> Result<()> {
    check(
        is_windows_executable_extension(Path::new("coblang.EXE"))
            && is_windows_executable_extension(Path::new("wrap.cmd"))
            && is_windows_executable_extension(Path::new("wrap.bat"))
            && is_windows_executable_extension(Path::new("wrap.com"))
            && !is_windows_executable_extension(Path::new("readme.txt"))
            && !is_windows_executable_extension(Path::new("noext")),
        "is_windows_executable_extension classification",
    )?;
    check(
        candidate_tool_filenames("coblang", TargetOsFamily::Windows).len() == 4
            && candidate_tool_filenames("coblang.exe", TargetOsFamily::Windows)
                == vec![String::from("coblang.exe")]
            && candidate_tool_filenames("coblang", TargetOsFamily::Linux)
                == vec![String::from("coblang")],
        "candidate_tool_filenames Windows vs Unix",
    )?;
    check(
        GnuOracleKind::Cobc.exe_name_for_os(TargetOsFamily::Windows) == "cobc_o2_bin.exe"
            && GnuOracleKind::Gcobol.exe_name_for_os(TargetOsFamily::Windows)
                == "gcobol_o2_bin.exe"
            && CoblangOptSlot::O2.exe_name_for_os(TargetOsFamily::Windows) == "coblang_o2_bin.exe"
            && CoblangOptSlot::O3.exe_name_for_os(TargetOsFamily::Windows) == "coblang_o3_bin.exe"
            && GnuOracleKind::Cobc.exe_name_for_os(TargetOsFamily::Linux) == "cobc_o2_bin"
            && GnuOracleKind::Gcobol.exe_name_for_os(TargetOsFamily::Linux) == "gcobol_o2_bin"
            && CoblangOptSlot::O2.exe_name_for_os(TargetOsFamily::Linux) == "coblang_o2_bin"
            && CoblangOptSlot::O3.exe_name_for_os(TargetOsFamily::Linux) == "coblang_o3_bin"
            && format_sandbox_run_command("a.exe", TargetOsFamily::Windows) == "'.\\a.exe'"
            && format_sandbox_run_command("a", TargetOsFamily::Linux) == "./a",
        "exe_name_for_os and format_sandbox_run_command",
    )?;
    exercise_ambient_hardware_metadata()?;
    exercise_windows_resolve_and_env()
}

/// Tests [`RunnerHardwareMetadata`], [`ReleaseTagName`], [`RequiredPlatformSet`], and `merge-reports` CLI parsing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn merge_reports_domain_and_cli_cover_all_branches() -> Result<()> {
    let hw_a = RunnerHardwareMetadata::try_new("macOS 15", "Apple M3", 8, "20", "2.0.0")?;
    let hw_b = RunnerHardwareMetadata::try_new("Ubuntu 24.04", "ARM Neoverse", 4, "20", "2.0.0")?;
    assert_value_traits(&hw_a, &hw_b)?;
    check(
        RunnerHardwareMetadata::try_new("os", "cpu", 0, "20", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("  ", "cpu", 2, "20", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("os", "", 2, "20", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("os", "cpu", 2, "", "2.0").is_err()
            && RunnerHardwareMetadata::try_new("os", "cpu", 2, "20", "").is_err(),
        "RunnerHardwareMetadata validation",
    )?;

    let tag_a = ReleaseTagName::new("v0.1.0")?;
    let tag_b = ReleaseTagName::new("v0.2.0-rc1")?;
    assert_value_traits(&tag_a, &tag_b)?;
    let mut tag_set = BTreeSet::new();
    tag_set.insert(tag_a.clone());
    check(
        tag_a.as_str() == "v0.1.0"
            && tag_set.contains(&tag_a)
            && ReleaseTagName::new("").is_err()
            && ReleaseTagName::new("v1 0").is_err()
            && ReleaseTagName::new("v1\x07").is_err(),
        "ReleaseTagName validation",
    )?;

    let empty_req = RequiredPlatformSet::empty();
    let five_req = RequiredPlatformSet::parse_csv("all-five")?;
    let csv_req = RequiredPlatformSet::parse_csv("macos-aarch64, linux-x86_64")?;
    assert_value_traits(&empty_req, &five_req)?;
    check(
        empty_req.is_empty()
            && !five_req.is_empty()
            && five_req.platforms().len() == 5
            && csv_req.platforms().len() == 2
            && RequiredPlatformSet::parse_csv("   ").is_err()
            && RequiredPlatformSet::parse_csv("macos-aarch64,nope").is_err(),
        "RequiredPlatformSet validation",
    )?;

    exercise_merge_reports_cli_parsing()
}
