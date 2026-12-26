//! Shared test helper functions `helpers_ext_1` for `bench_coverage`.

use super::*;

/// Exercises `Default`, `Clone`, `PartialEq`, and `Debug` on zero-sized unit structs `val`.
///
/// # Arguments
///
/// * `val` - Sample default-constructible value.
///
/// # Errors
///
/// Returns [`CoblangError`] if clone/default equality or `Debug` formatting fails.
pub(super) fn assert_unit_struct_traits<T: Clone + Default + Eq + Debug>(val: &T) -> Result<()> {
    let cloned = val.clone();
    let def = T::default();
    check(
        *val == cloned && *val == def && !format!("{val:?}").is_empty(),
        "unit struct Clone/Default/Eq/Debug traits",
    )
}

/// Exercises full green 4-way `UpdateInPlace`, `CheckSynchronized`, `--json-out`, and write faults.
///
/// # Arguments
///
/// * `base` - Baseline [`BenchmarkCliArgs`].
/// * `env` - Shared [`ToolSearchEnv`].
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
pub(super) fn exercise_successful_update_check_and_print_modes(
    base: &BenchmarkCliArgs,
    env: &ToolSearchEnv,
) -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&vfs);
    let runner = RecordedProcessRunner::new();

    push_four_way_responses(&runner, b"42\r\n", b"42\n", b"42\n", b"42\n", 8);
    let rep = run_benchmark_suite(base, env, &vfs, &runner)?;
    let synced_md = vfs.read_to_string(Path::new("/repo/BENCHMARKS.md"))?;
    let exported_json = vfs.read_to_string(Path::new("/repo/bench.json"))?;
    check(
        rep.rows.len() == 1 && synced_md.contains("`01`") && exported_json.contains("\"bench_01\""),
        "4-way update-in-place and json export",
    )?;

    let mut check_cfg = base.clone();
    check_cfg.update_mode = TableUpdateMode::CheckSynchronized;
    check_cfg.json_out = None;
    check_cfg.rt_lib_dir = Some(PathBuf::from("/explicit_rt"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(&check_cfg, env, &vfs, &runner).is_ok(),
        "check mode passes when synchronized",
    )?;

    vfs.put_file(
        Path::new("/repo/BENCHMARKS.md"),
        format!("{BENCHMARK_TABLE_START}\nstale\n{BENCHMARK_TABLE_END}").as_bytes(),
    );
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(&check_cfg, env, &vfs, &runner).is_err(),
        "check mode rejects stale markdown",
    )?;

    let ro_md_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&ro_md_fs);
    ro_md_fs.inject_write_fault(Path::new("/repo/BENCHMARKS.md"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(base, env, &ro_md_fs, &runner).is_err(),
        "markdown_out write fault",
    )?;

    let json_fault_fs = InMemoryBenchmarkFs::new();
    seed_four_way_vfs(&json_fault_fs);
    json_fault_fs.inject_fault(Path::new("/repo/bench.json"));
    push_four_way_responses(&runner, b"42\n", b"42\n", b"42\n", b"42\n", 8);
    check(
        run_benchmark_suite(base, env, &json_fault_fs, &runner).is_err(),
        "json_out write fault",
    )?;

    exercise_print_only_and_cli_runner(&runner)
}

/// Exercises `PrintOnly` mode with both GNU oracles disabled and `run_bench_cli` exit codes.
///
/// # Arguments
///
/// * `runner` - Shared [`RecordedProcessRunner`].
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
pub(super) fn exercise_print_only_and_cli_runner(runner: &RecordedProcessRunner) -> Result<()> {
    runner.clear();
    let env_no_rt = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let single_fs = InMemoryBenchmarkFs::new();
    single_fs.add_executable("/bin/coblang");
    single_fs.add_executable("/bin/hyperfine");
    single_fs.put_file(Path::new("/repo/suite/bench_01.cob"), b"ID.\n");
    let sb = Path::new("/work/bench_01");
    for slot in [CoblangOptSlot::O2, CoblangOptSlot::O3] {
        let sdir = sb.join(slot.sandbox_subdir_name());
        single_fs.put_file(&sdir.join(slot.exe_name()), &[0_u8; 2_048]);
        single_fs.put_file(&sdir.join(slot.compile_json_name()), SAMPLE_HF_V2_JSON);
        single_fs.put_file(&sdir.join(slot.run_json_name()), SAMPLE_HF_V2_JSON);
    }
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    check(
        run_bench_cli(
            &cli_vec(&["--help"]),
            Path::new("/repo"),
            &env_no_rt,
            &single_fs,
            runner,
            &mut out_buf,
            &mut err_buf,
        ) == 0
            && run_bench_cli(
                &cli_vec(&["--bad"]),
                Path::new("/repo"),
                &env_no_rt,
                &single_fs,
                runner,
                &mut out_buf,
                &mut err_buf,
            ) == 2
            && run_bench_cli(
                &cli_vec(&["--update-mode", "print-only"]),
                Path::new("/repo"),
                &env_no_rt,
                &single_fs,
                runner,
                &mut out_buf,
                &mut err_buf,
            ) == 1,
        "run_bench_cli help, invalid flag, and error exit codes",
    )?;

    runner.push_ok(b"coblang 0.0.2\n");
    runner.push_ok(b"");
    runner.push_ok(b"OK\n");
    runner.push_ok(b"");
    runner.push_ok(b"OK\n");
    for _ in 0..4 {
        runner.push_ok(b"");
    }
    out_buf.clear();
    let ok_code = run_bench_cli(
        &cli_vec(&[
            "--suite-dir",
            "/repo/suite",
            "--work-dir",
            "/work",
            "--cobc-mode",
            "disabled",
            "--gcobol-mode",
            "disabled",
            "--update-mode",
            "print-only",
        ]),
        Path::new("/repo"),
        &env_no_rt,
        &single_fs,
        runner,
        &mut out_buf,
        &mut err_buf,
    );
    check(
        ok_code == 0 && String::from_utf8_lossy(&out_buf).contains("completed 1 workload(s)"),
        "run_bench_cli print-only success",
    )
}

/// Exercises `StdBenchmarkProcessRunner` subprocess lifecycles and the compiled `coblang-bench` binary.
///
/// # Arguments
///
/// * `std_proc` - Production [`StdBenchmarkProcessRunner`] adapter.
/// * `tmp` - Temporary working directory.
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected subprocess results.
pub(super) fn exercise_real_process_runner_and_binary(
    std_proc: StdBenchmarkProcessRunner,
    tmp: &Path,
) -> Result<()> {
    #[cfg(not(windows))]
    let (shell_prog, ok_args, err_args, slow_args) = (
        PathBuf::from("/bin/sh"),
        cli_vec(&["-c", "printf 'hi'; printf 'warn' >&2; exit 0"]),
        cli_vec(&["-c", "exit 3"]),
        cli_vec(&["-c", "sleep 5"]),
    );
    #[cfg(windows)]
    let (shell_prog, ok_args, err_args, slow_args) = (
        PathBuf::from("cmd"),
        cli_vec(&["/C", "<nul set /p =hi& echo warn>&2& exit /b 0"]),
        cli_vec(&["/C", "exit /b 3"]),
        cli_vec(&["/C", "ping -n 6 127.0.0.1 >NUL"]),
    );
    let ok_spec = BenchCommandSpec {
        program: shell_prog.clone(),
        args: ok_args,
        cwd: tmp.to_path_buf(),
        env: vec![(String::from("FOO"), String::from("BAR"))],
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
    };
    let mut err_spec = ok_spec.clone();
    err_spec.args = err_args;
    assert_value_traits(&ok_spec, &err_spec)?;

    let out_ok = std_proc.run_command(&ok_spec)?;
    let out_nz = std_proc.run_command(&err_spec)?;
    assert_value_traits(&out_ok, &out_nz)?;
    check(
        out_ok.exit_code == Some(0)
            && out_ok.stdout_utf8("sh")?.trim_end() == "hi"
            && out_ok.stderr_trimmed_lossy() == "warn"
            && out_nz.exit_code == Some(3),
        "StdBenchmarkProcessRunner normal exits",
    )?;

    let bad_spawn = BenchCommandSpec {
        program: tmp.join("does_not_exist_bin"),
        args: Vec::new(),
        cwd: tmp.to_path_buf(),
        env: Vec::new(),
        timeout: BenchmarkTimeoutMs::TEN_SECONDS,
    };
    check(
        std_proc.run_command(&bad_spawn).is_err(),
        "StdBenchmarkProcessRunner spawn failure",
    )?;

    let mut slow_env = Vec::new();
    for key in ["PATH", "SystemRoot", "COMSPEC"] {
        if let Ok(val) = std::env::var(key) {
            slow_env.push((String::from(key), val));
        }
    }
    let slow_spec = BenchCommandSpec {
        program: shell_prog,
        args: slow_args,
        cwd: tmp.to_path_buf(),
        env: slow_env,
        timeout: BenchmarkTimeoutMs::new(60)?,
    };
    let timed_out = std_proc.run_command(&slow_spec)?;
    check(
        timed_out.timeout_state == ProcessTimeoutState::TimedOut,
        "StdBenchmarkProcessRunner timeout kill",
    )?;

    let bin_exe = Path::new(env!("CARGO_BIN_EXE_coblang-bench"));
    let st_help = Command::new(bin_exe).arg("--help").status()?;
    let st_bad = Command::new(bin_exe).arg("--unknown-opt").status()?;
    let bad_md_out = tmp.join("missing_parent_dir_xyz").join("BENCH.md");
    let st_err = Command::new(bin_exe)
        .arg("--markdown-out")
        .arg(&bad_md_out)
        .status()?;
    check(
        st_help.code() == Some(0)
            && st_bad.code() == Some(2)
            && st_err.code() == Some(1)
            && !ToolSearchEnv::from_process_env().ambient_env.is_empty(),
        "coblang-bench binary exit codes",
    )
}

/// Exercises pass and `CoblangError::BenchmarkRegressionExceeded` branches across workload, total, and `-O3 vs -O2` ratchets.
///
/// # Arguments
///
/// * `tol5` - Validated `5%` `-O3 vs -O2` tolerance.
///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected test outcomes.
pub(super) fn exercise_ratchet_ceiling_matrix(tol5: O3SlowdownTolerancePct) -> Result<()> {
    let mk_metrics = |exec_us: u64| CompilerModeMetrics {
        compile: SampleStats {
            median: Microseconds::from_raw(1_000),
            stddev: Microseconds::from_raw(10),
            peak_rss: ByteSize::from_raw(1_024),
        },
        execution: SampleStats {
            median: Microseconds::from_raw(exec_us),
            stddev: Microseconds::from_raw(5),
            peak_rss: ByteSize::from_raw(1_024),
        },
        binary_size: ByteSize::from_raw(4_096),
    };

    let row_measured = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("bench_01")?,
        cobc: OracleSlotState::Measured(mk_metrics(100)),
        gcobol: OracleSlotState::Measured(mk_metrics(100)),
        coblang_o2: mk_metrics(80),
        coblang_o3: mk_metrics(82),
        wasm: None,
    };
    let row_unavail = BenchmarkWorkloadRow {
        stem: WorkloadStem::new("bench_02")?,
        cobc: OracleSlotState::Unavailable {
            reason: String::from("not installed"),
        },
        gcobol: OracleSlotState::Unavailable {
            reason: String::from("not installed"),
        },
        coblang_o2: mk_metrics(80),
        coblang_o3: mk_metrics(90),
        wasm: None,
    };

    let mut args = sample_bench_args()?;
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(1.0)?);
    args.max_geomean_ratio = Some(SpeedupRatioCeiling::try_new(1.0)?);
    args.max_total_ratio = Some(SpeedupRatioCeiling::try_new(1.0)?);
    args.o3_vs_o2_tolerance = Some(tol5);
    verify_regression_ratchets(&args, core::slice::from_ref(&row_measured))?;

    // Unavailable oracle slots skip oracle ratio checks; O3 90 vs O2 80 (+12.5%) fails 5% tolerance!
    check(
        matches!(
            verify_regression_ratchets(&args, &[row_measured.clone(), row_unavail]),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::O3VsO2,
                ..
            })
        ),
        "o3-vs-o2 regression detected",
    )?;

    // Workload ceiling exceeded: 0.82 > 0.81 fails on O3; 0.80 > 0.70 fails on O2.
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(0.81)?);
    check(
        matches!(
            verify_regression_ratchets(&args, core::slice::from_ref(&row_measured)),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::WorkloadRatio,
                ..
            })
        ),
        "workload-ratio O3 ceiling exceeded",
    )?;
    args.max_workload_ratio = None;
    args.max_geomean_ratio = Some(SpeedupRatioCeiling::try_new(0.81)?);
    check(
        matches!(
            verify_regression_ratchets(&args, core::slice::from_ref(&row_measured)),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::GeomeanRatio,
                ..
            })
        ),
        "geomean-ratio ceiling exceeded",
    )?;
    args.max_geomean_ratio = None;
    args.max_total_ratio = Some(SpeedupRatioCeiling::try_new(0.81)?);
    check(
        matches!(
            verify_regression_ratchets(&args, core::slice::from_ref(&row_measured)),
            Err(CoblangError::BenchmarkRegressionExceeded {
                metric: coblang_common::BenchmarkRegressionMetric::TotalRatio,
                ..
            })
        ),
        "total-ratio ceiling exceeded",
    )
}

/// Exercises real mock `coblang`, `cobc`, `gcobol`, and `hyperfine` shell executables across `--gcobol-mode required` and `auto`.
/// Compiles a small C source string into `out_exe` using `cl.exe` on Windows MSVC.
///
/// # Arguments
///
/// * `work_dir` - Temporary working directory for `.c`/`.obj` scratch files.
/// * `c_name` - Scratch C filename inside `work_dir`.
/// * `out_exe` - Destination `.exe` path.
/// * `c_source` - ANSI C source code.
///
/// # Errors
///
/// Returns [`CoblangError`] if writing the C source or invoking `cl.exe` fails.
#[cfg(windows)]
pub(super) fn compile_c_mock_with_msvc(
    work_dir: &Path,
    c_name: &str,
    out_exe: &Path,
    c_source: &str,
) -> Result<()> {
    let c_path = work_dir.join(c_name);
    std::fs::write(&c_path, c_source)?;
    let status = Command::new("cl.exe")
        .current_dir(work_dir)
        .args(["/nologo", "/MD"])
        .arg(&c_path)
        .arg(format!("/Fe:{}", out_exe.display()))
        .status()?;
    check(status.success(), "compiled mock binary with cl.exe")
}

/// Exercises real `StdBenchmarkProcessRunner` + `StdBenchmarkFs` with mock GNU binaries across `auto` and `required` modes.
///
/// Stages mock `coblang`, `cobc`, `gcobol`, and `hyperfine` executables into `bin_dir` and returns `gcobol`'s path.
///
/// # Arguments
///
/// * `tmp` - Scratch root directory for Windows `.c` compilations.
/// * `bin_dir` - Destination mock binary directory.
///
/// # Errors
///
/// Returns [`CoblangError`] on filesystem or mock compiler build errors.
pub(super) fn stage_mock_gnu_and_hyperfine_binaries(tmp: &Path, bin_dir: &Path) -> Result<PathBuf> {
    #[cfg(not(windows))]
    {
        _ = tmp;
        let compiler_script = "#!/bin/sh\n\
if [ \"$1\" = \"--version\" ]; then echo \"${0##*/} 1.2.3\"; exit 0; fi\n\
out=\"\"\n\
while [ $# -gt 0 ]; do\n\
  if [ \"$1\" = \"-o\" ]; then shift; out=\"$1\"; fi\n\
  shift\n\
done\n\
printf '#!/bin/sh\\necho MOCK_OK\\n' > \"$out\"\n\
/bin/chmod +x \"$out\"\n";
        let hf_script = "#!/bin/sh\n\
json=\"\"\n\
while [ $# -gt 0 ]; do\n\
  if [ \"$1\" = \"--export-json\" ]; then shift; json=\"$1\"; fi\n\
  shift\n\
done\n\
printf '{\"results\":[{\"summary\":{\"time_wall_clock\":{\"median\":0.010,\"stddev\":0.001},\"memory_peak_resident\":{\"median\":2097152.0}}}]}' > \"$json\"\n";

        for name in ["coblang", "cobc", "gcobol"] {
            let p = bin_dir.join(name);
            std::fs::write(&p, compiler_script)?;
            set_unix_mode(&p, 0o755)?;
        }
        let hf_p = bin_dir.join("hyperfine");
        std::fs::write(&hf_p, hf_script)?;
        set_unix_mode(&hf_p, 0o755)?;
        Ok(bin_dir.join("gcobol"))
    }
    #[cfg(windows)]
    {
        let stub_exe = tmp.join("mock_ok.exe");
        compile_c_mock_with_msvc(
            tmp,
            "mock_ok.c",
            &stub_exe,
            "#include <stdio.h>\nint main(void) { puts(\"MOCK_OK\"); return 0; }\n",
        )?;
        let stub_posix = stub_exe.to_string_lossy().replace('\\', "/");
        let comp_exe = bin_dir.join("coblang.exe");
        compile_c_mock_with_msvc(
            tmp,
            "mock_compiler.c",
            &comp_exe,
            &format!(
                "#include <stdio.h>\n\
                 #include <string.h>\n\
                 int main(int argc, char **argv) {{\n\
                     char *out_path = NULL;\n\
                     int i;\n\
                     for (i = 1; i < argc; ++i) {{\n\
                         if (strcmp(argv[i], \"--version\") == 0) {{ puts(\"mock_compiler 1.2.3\"); return 0; }}\n\
                         if (strcmp(argv[i], \"-o\") == 0 && i + 1 < argc) {{ out_path = argv[++i]; }}\n\
                     }}\n\
                     if (out_path != NULL) {{\n\
                         FILE *src = fopen(\"{stub_posix}\", \"rb\");\n\
                         FILE *dst = fopen(out_path, \"wb\");\n\
                         char buf[4096];\n\
                         size_t n;\n\
                         if (src == NULL || dst == NULL) return 1;\n\
                         while ((n = fread(buf, 1, sizeof(buf), src)) > 0) {{ fwrite(buf, 1, n, dst); }}\n\
                         fclose(src);\n\
                         fclose(dst);\n\
                     }}\n\
                     return 0;\n\
                 }}\n"
            ),
        )?;
        std::fs::copy(&comp_exe, bin_dir.join("cobc.exe"))?;
        std::fs::copy(&comp_exe, bin_dir.join("gcobol.exe"))?;

        compile_c_mock_with_msvc(
            tmp,
            "mock_hyperfine.c",
            &bin_dir.join("hyperfine.exe"),
            "#include <stdio.h>\n\
             #include <string.h>\n\
             int main(int argc, char **argv) {\n\
                 char *jf = NULL;\n\
                 int i;\n\
                 for (i = 1; i + 1 < argc; ++i) {\n\
                     if (strcmp(argv[i], \"--export-json\") == 0) { jf = argv[++i]; }\n\
                 }\n\
                 if (jf != NULL) {\n\
                     FILE *f = fopen(jf, \"wb\");\n\
                     if (f == NULL) return 1;\n\
                     fputs(\"{\\\"results\\\":[{\\\"summary\\\":{\\\"time_wall_clock\\\":{\\\"median\\\":0.010,\\\"stddev\\\":0.001},\\\"memory_peak_resident\\\":{\\\"median\\\":2097152.0}}}]}\\n\", f);\n\
                     fclose(f);\n\
                 }\n\
                 return 0;\n\
             }\n",
        )?;
        Ok(bin_dir.join("gcobol.exe"))
    }
}

///
/// # Errors
///
/// Returns [`CoblangError`] on unexpected filesystem or subprocess errors.
pub(super) fn exercise_mock_gnu_binaries_auto_and_required() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang_bench_mock_gnu_{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&tmp);
    let bin_dir = tmp.join("bin");
    let suite_dir = tmp.join("suite");
    let work_dir = tmp.join("work");
    std::fs::create_dir_all(&bin_dir)?;
    std::fs::create_dir_all(&suite_dir)?;
    std::fs::write(
        suite_dir.join("bench_01_mock.cob"),
        b"IDENTIFICATION DIVISION.\n",
    )?;
    let md_path = tmp.join("BENCHMARKS.md");
    std::fs::write(
        &md_path,
        format!("# Mock\n{BENCHMARK_TABLE_START}\nold\n{BENCHMARK_TABLE_END}\n"),
    )?;
    let gcobol_bin_path = stage_mock_gnu_and_hyperfine_binaries(&tmp, &bin_dir)?;

    let sys_path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let combined_path = format!("{}{sep}{sys_path}", bin_dir.display());
    let mut mock_ambient = vec![(String::from("PATH"), combined_path)];
    for key in ["SystemRoot", "COMSPEC"] {
        if let Ok(val) = std::env::var(key) {
            mock_ambient.push((String::from(key), val));
        }
    }
    let env = ToolSearchEnv::from_raw_parts(None, Some(bin_dir.as_os_str()), mock_ambient);
    let fs = StdBenchmarkFs;
    let proc_runner = StdBenchmarkProcessRunner;

    // 1. Both `--cobc-mode required` and `--gcobol-mode required` -> all 4 columns populated + ratchets pass!
    let mut args = BenchmarkCliArgs {
        suite_dir,
        tier: BenchmarkSuiteTier::Standard,
        markdown_out: md_path,
        json_out: None,
        work_dir,
        warmup_runs: WarmupCount::new(0)?,
        measured_runs: MeasuredRunCount::new(1)?,
        suite_filter: None,
        timeout: BenchmarkTimeoutMs::new(120_000)?,
        coblang_bin: None,
        cobc_bin: None,
        gcobol_bin: None,
        hyperfine_bin: None,
        rt_lib_dir: None,
        cobc_mode: CompilerAvailabilityMode::Required,
        gcobol_mode: CompilerAvailabilityMode::Required,
        wasm_mode: CompilerAvailabilityMode::Disabled,
        wasmtime_bin: None,
        platform_override: Some(BenchmarkHostPlatform::LinuxX86_64),
        update_mode: TableUpdateMode::UpdateInPlace,
        max_workload_ratio: Some(SpeedupRatioCeiling::try_new(1.5)?),
        max_geomean_ratio: Some(SpeedupRatioCeiling::try_new(1.5)?),
        max_total_ratio: Some(SpeedupRatioCeiling::try_new(1.5)?),
        o3_vs_o2_tolerance: Some(O3SlowdownTolerancePct::try_new(10.0)?),
        wasm_o3_vs_o2_tolerance: None,
        max_wasm_oz_bytes: None,
    };
    let rep4 = run_benchmark_suite(&args, &env, &fs, &proc_runner)?;
    check(
        rep4.rendered_table.contains("cobc 1.2.3")
            && rep4.rendered_table.contains("gcobol 1.2.3")
            && !rep4.rendered_table.contains("N/A"),
        "4-way mock execution populated all 4 compiler columns",
    )?;

    // 2. Regression ceiling failure inside `run_benchmark_suite` (`1.000x > 0.500x`).
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(0.5)?);
    check(
        matches!(
            run_benchmark_suite(&args, &env, &fs, &proc_runner),
            Err(CoblangError::BenchmarkRegressionExceeded { .. })
        ),
        "run_benchmark_suite propagates BenchmarkRegressionExceeded",
    )?;

    // 3. Remove `gcobol`: `--gcobol-mode required` fails, while `--gcobol-mode auto` marks `gcobol` `N/A`!
    std::fs::remove_file(&gcobol_bin_path)?;
    args.max_workload_ratio = Some(SpeedupRatioCeiling::try_new(1.5)?);
    check(
        matches!(
            run_benchmark_suite(&args, &env, &fs, &proc_runner),
            Err(CoblangError::BenchmarkToolMissing { .. })
        ),
        "--gcobol-mode required rejects missing gcobol",
    )?;
    args.gcobol_mode = CompilerAvailabilityMode::AutoDetect;
    let rep_auto = run_benchmark_suite(&args, &env, &fs, &proc_runner)?;
    std::fs::remove_dir_all(&tmp)?;
    check(
        rep_auto.rendered_table.contains("N/A (not installed)"),
        "--gcobol-mode auto renders N/A when gcobol is absent",
    )
}

/// Sets Unix permission mode `mode` on `path` (no-op on Windows).
///
/// # Arguments
///
/// * `path` - File path to update.
/// * `mode` - Octal permission mask.
///
/// # Errors
///
/// Propagates `std::fs::set_permissions` or metadata errors.
pub(super) fn set_unix_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ignored = core::hint::black_box(&(mode));
        let _ignored = std::fs::metadata(path)?;
    }
    Ok(())
}

/// Exercises every branch of `extract_llvm_version_from_banner` and `detect_ambient_hardware_metadata`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any hardware metadata extraction branch fails.
pub(super) fn exercise_ambient_hardware_metadata() -> Result<()> {
    check(
        extract_llvm_version_from_banner("coblang 0.0.2 [MLIR/LLVM 20]") == "20"
            && extract_llvm_version_from_banner("coblang 0.0.2 [MLIR/LLVM ]") == "unknown"
            && extract_llvm_version_from_banner("coblang 0.0.2 [MLIR/LLVM 20") == "unknown"
            && extract_llvm_version_from_banner("coblang 0.0.2") == "unknown",
        "extract_llvm_version_from_banner branches",
    )?;

    let empty_env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    check(
        detect_ambient_hardware_metadata(
            BenchmarkHostPlatform::LinuxX86_64,
            "coblang 0.0.2 [MLIR/LLVM 20]",
            &empty_env,
        )
        .is_none(),
        "empty ambient env yields None hardware metadata",
    )?;

    let full_env = ToolSearchEnv::from_raw_parts(
        None,
        None,
        vec![
            (
                String::from("COBLANG_BENCH_OS_VERSION"),
                String::from("macOS 15.4"),
            ),
            (
                String::from("COBLANG_BENCH_CPU_MODEL"),
                String::from("Apple M3 Max"),
            ),
            (
                String::from("COBLANG_BENCH_LOGICAL_CORES"),
                String::from("16"),
            ),
            (
                String::from("COBLANG_BENCH_HYPERFINE_VERSION"),
                String::from("hyperfine 2.0.0"),
            ),
        ],
    );
    let hw_full = detect_ambient_hardware_metadata(
        BenchmarkHostPlatform::MacOsAarch64,
        "coblang 0.0.2 [MLIR/LLVM 20]",
        &full_env,
    );
    check(
        hw_full.as_ref().map(|h| h.logical_cores.get()) == Some(16)
            && hw_full.as_ref().map(|h| h.llvm_version.as_str()) == Some("20"),
        "full ambient env populates RunnerHardwareMetadata",
    )?;

    let fallback_env = ToolSearchEnv::from_raw_parts(
        None,
        None,
        vec![
            (String::from("ImageOS"), String::from("ubuntu24")),
            (
                String::from("COBLANG_BENCH_LOGICAL_CORES"),
                String::from("invalid"),
            ),
        ],
    );
    let hw_fb = detect_ambient_hardware_metadata(
        BenchmarkHostPlatform::LinuxAarch64,
        "coblang 0.0.2",
        &fallback_env,
    );
    check(
        hw_fb.as_ref().map(|h| h.logical_cores.get()) == Some(1)
            && hw_fb.as_ref().map(|h| h.cpu_model.as_str()) == Some("aarch64-unknown-linux-gnu")
            && hw_fb.as_ref().map(|h| h.hyperfine_version.as_str()) == Some("hyperfine"),
        "ImageOS fallback populates defaults",
    )?;

    let blank_runner_env = ToolSearchEnv::from_raw_parts(
        None,
        None,
        vec![(String::from("RUNNER_OS"), String::from("   "))],
    );
    check(
        detect_ambient_hardware_metadata(
            BenchmarkHostPlatform::WindowsX86_64,
            "coblang 0.0.2",
            &blank_runner_env,
        )
        .is_none(),
        "blank RUNNER_OS rejected by RunnerHardwareMetadata::try_new",
    )
}

/// Exercises `resolve_binary_for_os` and `build_subprocess_env_for_os` across Windows `PATHEXT` and `PATH` states.
///
/// # Errors
///
/// Returns [`CoblangError`] if any Windows binary resolution or env assertion fails.
pub(super) fn exercise_windows_resolve_and_env() -> Result<()> {
    use coblang_common::BenchmarkToolRole as Role;
    let vfs = InMemoryBenchmarkFs::default();
    vfs.add_executable("/sib/hyperfine.cmd");
    vfs.add_executable("/pdir/cobc.bat");
    let tenv = ToolSearchEnv {
        sibling_bin_dir: Some(PathBuf::from("/sib")),
        path_dirs: vec![PathBuf::from("/pdir")],
        ambient_env: vec![
            (String::from("Path"), String::from("C:\\Windows\\System32")),
            (String::from("SystemRoot"), String::from("C:\\Windows")),
            (String::from("LIB"), String::from("C:\\VC\\lib")),
        ],
    };
    let win = TargetOsFamily::Windows;
    check(
        tenv.resolve_binary_for_os(Role::Hyperfine, "hyperfine", None, &vfs, win)?
            == Path::new("/sib/hyperfine.cmd")
            && tenv.resolve_binary_for_os(Role::Cobc, "cobc", None, &vfs, win)?
                == Path::new("/pdir/cobc.bat")
            && tenv
                .resolve_binary_for_os(Role::Gcobol, "nope", None, &vfs, win)
                .is_err()
            && tenv.resolve_binary_for_os(
                Role::Hyperfine,
                "nope",
                Some(Path::new("/sib/hyperfine.cmd")),
                &vfs,
                win,
            )? == Path::new("/sib/hyperfine.cmd")
            && tenv
                .resolve_binary_for_os(
                    Role::Coblang,
                    "nope",
                    Some(Path::new("/missing.exe")),
                    &vfs,
                    win,
                )
                .is_err(),
        "resolve_binary_for_os Windows PATHEXT probing",
    )?;
    let dummy_args = sample_bench_args()?;
    let win_env = build_subprocess_env_for_os(
        &dummy_args,
        Path::new("C:/sdk/bin/coblang.exe"),
        &tenv,
        TargetOsFamily::Windows,
    );
    let no_path_tenv = ToolSearchEnv {
        sibling_bin_dir: None,
        path_dirs: Vec::new(),
        ambient_env: vec![
            (String::from("COBLANG_RT_LIB_DIR"), String::from("C:\\rt")),
            (String::from("SystemRoot"), String::from("C:\\Windows")),
        ],
    };
    let win_env_no_path = build_subprocess_env_for_os(
        &BenchmarkCliArgs {
            rt_lib_dir: None,
            ..dummy_args.clone()
        },
        Path::new("C:/sdk/bin/coblang.exe"),
        &no_path_tenv,
        TargetOsFamily::Windows,
    );
    let win_env_no_rt = build_subprocess_env_for_os(
        &BenchmarkCliArgs {
            rt_lib_dir: None,
            ..dummy_args.clone()
        },
        Path::new("coblang.exe"),
        &tenv,
        TargetOsFamily::Windows,
    );
    let posix_search = ToolSearchEnv {
        sibling_bin_dir: None,
        path_dirs: Vec::new(),
        ambient_env: vec![(String::from("PATH"), String::from("/usr/bin"))],
    };
    let posix_sub_env = build_subprocess_env_for_os(
        &dummy_args,
        Path::new("/sdk/bin/coblang"),
        &posix_search,
        TargetOsFamily::Linux,
    );
    check(
        win_env
            .iter()
            .any(|(k, v)| k == "PATH" && v.contains("C:\\Windows\\System32"))
            && win_env.iter().any(|(k, _)| k == "SystemRoot")
            && win_env.iter().any(|(k, _)| k == "LIB")
            && win_env_no_path.iter().any(|(k, _)| k == "PATH")
            && win_env_no_rt.iter().any(|(k, _)| k == "PATH")
            && posix_search.get_env_for_os("PATH", TargetOsFamily::Linux) == Some("/usr/bin")
            && posix_sub_env
                .iter()
                .any(|(k, v)| k == "PATH" && v == "/usr/bin"),
        "build_subprocess_env_for_os Windows PATH prepending and MSVC forwarding",
    )?;
    exercise_oracle_env_isolation_and_overrides()
}

/// Exercises `resolve_oracle_override_for_os`, `override_env_var`, and `build_oracle_subprocess_env_for_os`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any oracle env isolation assertion fails.
pub(super) fn exercise_oracle_env_isolation_and_overrides() -> Result<()> {
    check(
        GnuOracleKind::Cobc.override_env_var() == "COBC_BIN"
            && GnuOracleKind::Gcobol.override_env_var() == "GCOBOL_BIN",
        "override_env_var names",
    )?;

    let env_full = ToolSearchEnv {
        sibling_bin_dir: None,
        path_dirs: Vec::new(),
        ambient_env: vec![
            (String::from("COBC_BIN"), String::from(" C:/msys/cobc.exe ")),
            (String::from("GCOBOL_BIN"), String::from("   ")),
            (
                String::from("COBC_EXTRA_PATH"),
                String::from("C:\\msys\\bin"),
            ),
            (
                String::from("COB_CONFIG_DIR"),
                String::from("C:\\msys\\cfg"),
            ),
            (
                String::from("COB_LIBS"),
                String::from("-LC:/msys/lib -lcob"),
            ),
            (
                String::from("GCOBOL_EXTRA_PATH"),
                String::from("/opt/gcobol/bin"),
            ),
            (
                String::from("GCOBOL_LD_LIBRARY_PATH"),
                String::from("/opt/gcobol/lib64"),
            ),
        ],
    };
    check(
        env_full.resolve_oracle_override_for_os(
            "COBC_BIN",
            Some(Path::new("/cli/cobc")),
            TargetOsFamily::Windows,
        ) == Some(PathBuf::from("/cli/cobc"))
            && env_full.resolve_oracle_override_for_os("COBC_BIN", None, TargetOsFamily::Windows)
                == Some(PathBuf::from("C:/msys/cobc.exe"))
            && env_full
                .resolve_oracle_override_for_os("GCOBOL_BIN", None, TargetOsFamily::Linux)
                .is_none()
            && env_full
                .resolve_oracle_override_for_os("ABSENT", None, TargetOsFamily::Linux)
                .is_none(),
        "resolve_oracle_override_for_os branches",
    )?;
    exercise_oracle_subprocess_env_matrix(&env_full)
}

/// Exercises `build_oracle_subprocess_env_for_os` across Windows, Linux, populated, and bare environments.
///
/// # Arguments
///
/// * `env_full` - Populated [`ToolSearchEnv`] containing `COBC_*` and `GCOBOL_*` overrides.
///
/// # Errors
///
/// Returns [`CoblangError`] if any environment vector check fails.
pub(super) fn exercise_oracle_subprocess_env_matrix(env_full: &ToolSearchEnv) -> Result<()> {
    let base_with_vars = vec![
        (String::from("PATH"), String::from("C:\\VC\\bin")),
        (String::from("LD_LIBRARY_PATH"), String::from("/usr/lib")),
    ];
    let cobc_win = build_oracle_subprocess_env_for_os(
        &base_with_vars,
        GnuOracleKind::Cobc,
        env_full,
        TargetOsFamily::Windows,
    );
    let cobc_empty = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Cobc,
        env_full,
        TargetOsFamily::Linux,
    );
    let gcob_linux = build_oracle_subprocess_env_for_os(
        &base_with_vars,
        GnuOracleKind::Gcobol,
        env_full,
        TargetOsFamily::Linux,
    );
    let gcob_empty = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Gcobol,
        env_full,
        TargetOsFamily::Windows,
    );
    let bare_env = ToolSearchEnv::from_raw_parts(None, None, Vec::new());
    let cobc_bare = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Cobc,
        &bare_env,
        TargetOsFamily::Linux,
    );
    let gcob_bare = build_oracle_subprocess_env_for_os(
        &[],
        GnuOracleKind::Gcobol,
        &bare_env,
        TargetOsFamily::Linux,
    );
    check(
        cobc_win
            .iter()
            .any(|(k, v)| k == "PATH" && v == "C:\\msys\\bin;C:\\VC\\bin")
            && cobc_win.iter().any(|(k, _)| k == "COB_CONFIG_DIR")
            && cobc_win.iter().any(|(k, _)| k == "COB_LIBS")
            && cobc_empty
                .iter()
                .any(|(k, v)| k == "PATH" && v == "C:\\msys\\bin")
            && gcob_linux
                .iter()
                .any(|(k, v)| k == "LD_LIBRARY_PATH" && v == "/opt/gcobol/lib64:/usr/lib")
            && gcob_empty
                .iter()
                .any(|(k, v)| k == "LD_LIBRARY_PATH" && v == "/opt/gcobol/lib64")
            && cobc_bare.is_empty()
            && gcob_bare.is_empty(),
        "build_oracle_subprocess_env_for_os isolation",
    )
}

/// Exercises `parse_benchmark_cli` for `run-suite` and `merge-reports` subcommands.
///
/// # Errors
///
/// Returns [`CoblangError`] if any CLI parse assertion fails.
pub(super) fn exercise_merge_reports_cli_parsing() -> Result<()> {
    let cwd = Path::new("/repo");
    let explicit_run = parse_benchmark_cli(&cli_vec(&["run-suite", "--warmup", "1"]), cwd)?;
    let merge_help = parse_benchmark_cli(&cli_vec(&["merge-reports", "--help"]), cwd)?;
    let merge_cmd = parse_benchmark_cli(
        &cli_vec(&[
            "merge-reports",
            "--report",
            "a.json",
            "--report",
            "/abs/b.json",
            "--require-platforms",
            "all-five",
            "--tag",
            "v1.0.0",
            "--release-markdown-out",
            "REL.md",
            "--step-summary-out",
            "/tmp/sum.md",
            "--combined-json-out",
            "matrix.json",
        ]),
        cwd,
    )?;
    assert_value_traits(&explicit_run, &merge_cmd)?;
    check(
        merge_help == BenchmarkCliCommand::Help,
        "merge-reports help",
    )?;
    if let BenchmarkCliCommand::MergeReports(margs) = &merge_cmd {
        let mut margs_b = (**margs).clone();
        margs_b.tag = ReleaseTagName::new("v2.0.0")?;
        assert_value_traits(&**margs, &margs_b)?;
    }

    for bad in [
        &["merge-reports"][..],
        &["merge-reports", "--unknown"],
        &["merge-reports", "--report"],
        &["merge-reports", "--report", ""],
        &["merge-reports", "--require-platforms", "bad"],
        &["merge-reports", "--tag", "bad tag"],
        &["merge-reports", "--release-markdown-out", ""],
        &["merge-reports", "--step-summary-out", ""],
        &["merge-reports", "--combined-json-out", ""],
    ] {
        check(
            parse_benchmark_cli(&cli_vec(bad), cwd).is_err(),
            "invalid merge-reports flags rejected",
        )?;
    }
    Ok(())
}

/// Builds a synthetic [`BenchmarkSuiteReport`] for `platform` and `stems`.
///
/// # Arguments
///
/// * `platform` - Target [`BenchmarkHostPlatform`].
/// * `hardware` - Optional [`RunnerHardwareMetadata`].
/// * `stems` - Workload stem strings.
/// * `custom_unavail` - Optional custom unavailability string for `gcobol`.
///
/// # Errors
///
/// Returns [`CoblangError`] if workload stem construction fails.
pub(super) fn make_synthetic_report(
    platform: BenchmarkHostPlatform,
    hardware: Option<RunnerHardwareMetadata>,
    stems: &[&str],
    custom_unavail: Option<&str>,
) -> Result<BenchmarkSuiteReport> {
    let sample = SampleStats {
        median: Microseconds::from_raw(50_000),
        stddev: Microseconds::from_raw(1_000),
        peak_rss: ByteSize::from_raw(3_145_728),
    };
    let metrics = CompilerModeMetrics {
        compile: sample,
        execution: sample,
        binary_size: ByteSize::from_raw(51_200),
    };
    let mut rows = Vec::with_capacity(stems.len());
    for raw in stems {
        let gcobol = custom_unavail.map_or(OracleSlotState::Measured(metrics), |reason| {
            OracleSlotState::Unavailable {
                reason: reason.to_owned(),
            }
        });
        rows.push(BenchmarkWorkloadRow {
            stem: WorkloadStem::new(raw)?,
            cobc: OracleSlotState::Measured(metrics),
            gcobol,
            coblang_o2: metrics,
            coblang_o3: metrics,
            wasm: None,
        });
    }
    let meta = BenchmarkTableMeta {
        platform,
        coblang_version: "coblang 0.0.2",
        cobc_header: "cobc 3.2.0",
        gcobol_header: "gcobol 16.0",
    };
    let rendered_table = render_benchmark_table_with_meta(&rows, &meta);
    Ok(BenchmarkSuiteReport {
        platform,
        hardware,
        coblang_version: String::from("coblang 0.0.2"),
        cobc_header: String::from("cobc 3.2.0"),
        gcobol_header: String::from("gcobol 16.0"),
        rows,
        rendered_table,
    })
}
