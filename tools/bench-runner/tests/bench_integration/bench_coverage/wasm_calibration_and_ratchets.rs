//! Split test slice `wasm_calibration_and_ratchets` for `bench_coverage`.

use super::*;

/// Covers `--tier` invalid CLI token, `report_io.rs` malformed slot/merge error arms, and
/// `runner.rs` `resolve_wasm_toolchain` / `materialize_enterprise_suite` error propagation.
///
/// # Errors
///
/// Returns [`CoblangError`] if any valid setup call or `check` assertion fails.
#[test]
fn cli_tier_report_io_and_runner_setup_error_arms_coverage() -> Result<()> {
    check(
        parse_benchmark_cli(&cli_vec(&["--tier", "bogus-tier"]), Path::new("/repo")).is_err(),
        "invalid --tier value rejected",
    )?;

    let vfs = InMemoryBenchmarkFs::new();
    for bin_name in ["coblang", "coblang.exe", "hyperfine", "hyperfine.exe"] {
        vfs.add_executable(&format!("/bin/{bin_name}"));
    }
    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());

    let mut wasm_missing_args = sample_bench_args()?;
    wasm_missing_args.update_mode = TableUpdateMode::PrintOnly;
    wasm_missing_args.cobc_mode = CompilerAvailabilityMode::Disabled;
    wasm_missing_args.gcobol_mode = CompilerAvailabilityMode::Disabled;
    wasm_missing_args.wasm_mode = CompilerAvailabilityMode::Required;
    let r1 = RecordedProcessRunner::new();
    r1.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    r1.push_ok(b"hyperfine 1.19.0\n");
    check(
        run_benchmark_suite(&wasm_missing_args, &env, &vfs, &r1).is_err(),
        "missing wasmtime propagated through prepare_suite_exec_context",
    )?;

    let mut ent_fault_args = wasm_missing_args;
    ent_fault_args.wasm_mode = CompilerAvailabilityMode::Disabled;
    ent_fault_args.tier = BenchmarkSuiteTier::Enterprise;
    vfs.inject_fault(Path::new("/work/enterprise-suite"));
    let r2 = RecordedProcessRunner::new();
    r2.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    r2.push_ok(b"hyperfine 1.19.0\n");
    check(
        run_benchmark_suite(&ent_fault_args, &env, &vfs, &r2).is_err(),
        "materialize_enterprise_suite fault propagated",
    )?;

    let sample_metric = r#"{"compile_median_us":10,"compile_stddev_us":1,"compile_peak_rss_bytes":100,"run_median_us":20,"run_stddev_us":2,"run_peak_rss_bytes":200,"binary_bytes":300}"#;
    let base_json = format!(
        r#"{{"schema_version":1,"platform_slug":"linux-x86_64","target_triple":"x86_64-unknown-linux-gnu","coblang_version":"0.0.2","cobc_header":"cobc","gcobol_header":"gcobol","workloads":[{{"workload":"w1","cobc":null,"gcobol":null,"coblang_o2":{sample_metric},"coblang_o3":{sample_metric}}}]}}"#
    );
    let _valid = parse_benchmark_report_json("ok.json", &base_json)?;
    let bad_gcobol = base_json.replace(r#""gcobol":null"#, r#""gcobol":123"#);
    let bad_o3 = base_json.replace(
        &format!(r#""coblang_o3":{sample_metric}"#),
        r#""coblang_o3":{}"#,
    );
    check(
        parse_benchmark_report_json("g.json", &bad_gcobol).is_err()
            && parse_benchmark_report_json("o3.json", &bad_o3).is_err(),
        "gcobol and coblang_o3 schema failures propagated",
    )?;

    let merge_vfs = InMemoryBenchmarkFs::new();
    merge_vfs.put_file(Path::new("/bad.json"), b"{not_json");
    let tag = ReleaseTagName::new("v0.0.2")?;
    check(
        execute_merge_reports(
            &MergeReportsCliArgs {
                report_paths: vec![PathBuf::from("/bad.json")],
                required_platforms: RequiredPlatformSet::empty(),
                tag: tag.clone(),
                release_markdown_out: None,
                step_summary_out: None,
                combined_json_out: None,
            },
            &merge_vfs,
        )
        .is_err(),
        "execute_merge_reports invalid JSON propagated",
    )?;
    check(
        execute_merge_reports(
            &MergeReportsCliArgs {
                report_paths: Vec::new(),
                required_platforms: RequiredPlatformSet::empty(),
                tag,
                release_markdown_out: None,
                step_summary_out: None,
                combined_json_out: None,
            },
            &merge_vfs,
        )
        .is_err(),
        "execute_merge_reports empty alignment failure propagated",
    )
}

/// Covers every subprocess failure step and VFS fault path across `wasm_bench.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid setup calls or `check` assertions fail.
#[test]
fn wasm_bench_every_subprocess_and_vfs_error_arm_coverage() -> Result<()> {
    let mut args = sample_bench_args()?;
    args.work_dir = PathBuf::from("/repo/work");
    args.update_mode = TableUpdateMode::PrintOnly;
    let stem = WorkloadStem::new("w1")?;
    let full_seq: [&[u8]; 13] = [
        b"", b"OK\n", b"", b"OK\n", b"", b"OK\n", b"", b"OK\n", b"", b"", b"", b"", b"",
    ];

    let vfs = InMemoryBenchmarkFs::new();
    seed_wasm_workload_vfs(&vfs, Path::new("/repo/work/w1"));
    let runner = RecordedProcessRunner::new();
    for ok_prefix in 0..full_seq.len() {
        let wctx = WasmBenchContext {
            args: &args,
            coblang_bin: Path::new("/bin/coblang"),
            wasmtime_bin: Path::new("/bin/wasmtime"),
            has_wasm_opt: false,
            hyperfine_bin: Path::new("/bin/hyperfine"),
            subproc_env: &[],
            fs: &vfs,
            runner: &runner,
        };
        runner.clear();
        for out in full_seq.get(..ok_prefix).unwrap_or(&[]) {
            runner.push_ok(out);
        }
        check(
            measure_wasm_workload(
                &stem,
                "workload.cob",
                b"SRC",
                None,
                Path::new("/repo/work/w1"),
                &wctx,
            )
            .is_err(),
            "subprocess failure in measure_wasm_workload",
        )?;
    }

    for (fault_path, write_only) in [
        ("/repo/work/w1/slot_wasm_o2", false),
        ("/repo/work/w1/slot_wasm_o2/workload.cob", true),
        ("/repo/work/w1/slot_wasm_o2/coblang_wasm_o2.wasm", false),
        ("/repo/work/w1/slot_wasm_o3", false),
        ("/repo/work/w1/slot_wasm_o3/coblang_wasm_o3.cwasm", false),
        ("/repo/work/w1/slot_wasm_oz", false),
        ("/repo/work/w1/slot_wasm_o2/compile_wasm_o2.json", false),
    ] {
        let f_vfs = InMemoryBenchmarkFs::new();
        seed_wasm_workload_vfs(&f_vfs, Path::new("/repo/work/w1"));
        if write_only {
            f_vfs.inject_write_fault(Path::new(fault_path));
        } else {
            f_vfs.inject_fault(Path::new(fault_path));
        }
        let f_runner = RecordedProcessRunner::new();
        for out in full_seq {
            f_runner.push_ok(out);
        }
        let wctx = WasmBenchContext {
            args: &args,
            coblang_bin: Path::new("/bin/coblang"),
            wasmtime_bin: Path::new("/bin/wasmtime"),
            has_wasm_opt: false,
            hyperfine_bin: Path::new("/bin/hyperfine"),
            subproc_env: &[],
            fs: &f_vfs,
            runner: &f_runner,
        };
        check(
            measure_wasm_workload(
                &stem,
                "workload.cob",
                b"SRC",
                None,
                Path::new("/repo/work/w1"),
                &wctx,
            )
            .is_err(),
            "VFS fault in measure_wasm_workload",
        )?;
    }
    Ok(())
}

/// Covers companion WASM failure (`L1084`/`L1141`) and primary `wasm32-wasip1` WASM + oracle
/// failure propagation (`L1190`, `L1198`..`L1201`) in `runner.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid setup calls or `check` assertions fail.
#[test]
fn runner_companion_and_primary_wasm_oracle_error_arms_coverage() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    seed_companion_and_primary_wasm_vfs(&vfs);

    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let mut comp_args = sample_bench_args()?;
    comp_args.suite_filter = None;
    comp_args.json_out = None;
    comp_args.update_mode = TableUpdateMode::PrintOnly;
    comp_args.cobc_mode = CompilerAvailabilityMode::Disabled;
    comp_args.gcobol_mode = CompilerAvailabilityMode::Disabled;
    comp_args.platform_override = Some(BenchmarkHostPlatform::LinuxX86_64);
    comp_args.wasm_mode = CompilerAvailabilityMode::Required;

    let comp_runner = RecordedProcessRunner::new();
    for out in [
        &b"coblang 0.0.2 [MLIR/LLVM 20]\n"[..],
        b"wasmtime 29.0.1\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"",
        b"",
        b"",
    ] {
        comp_runner.push_ok(out);
    }
    check(
        run_benchmark_suite(&comp_args, &env, &vfs, &comp_runner).is_err(),
        "companion wasm failure propagated through L1141 and L1084",
    )?;

    let mut prim_args = comp_args;
    prim_args.platform_override = Some(BenchmarkHostPlatform::Wasm32Wasip1);
    prim_args.cobc_mode = CompilerAvailabilityMode::Required;
    prim_args.gcobol_mode = CompilerAvailabilityMode::Required;
    let prim_steps: [&[u8]; 25] = [
        b"coblang 0.0.2 [MLIR/LLVM 20]\n",
        b"cobc (GnuCOBOL) 3.2.0\n",
        b"gcobol (GCC) 15.1.0\n",
        b"wasmtime 29.0.1\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"",
        b"",
        b"",
        b"",
        b"",
        b"OK\n",
        b"",
        b"OK\n",
        b"",
        b"",
        b"",
        b"",
    ];
    for stop_at in [4_usize, 17, 19, 21, 23] {
        let r = RecordedProcessRunner::new();
        for out in prim_steps.get(..stop_at).unwrap_or(&[]) {
            r.push_ok(out);
        }
        check(
            run_benchmark_suite(&prim_args, &env, &vfs, &r).is_err(),
            "primary wasm32-wasip1 + oracle failure step propagated",
        )?;
    }
    let ok_r = RecordedProcessRunner::new();
    for out in prim_steps {
        ok_r.push_ok(out);
    }
    let _ok_rep = run_benchmark_suite(&prim_args, &env, &vfs, &ok_r)?;
    Ok(())
}
