//! Split test slice `report_schema_and_merge` for `bench_coverage`.

use super::*;

/// Tests lossless JSON round-trip, schema error paths, 5-platform alignment, and `execute_merge_reports`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn report_io_roundtrip_schema_and_merge_cover_all_branches() -> Result<()> {
    let hw = RunnerHardwareMetadata::try_new("Ubuntu 24.04", "AMD EPYC", 4, "20", "2.0.0")?;
    let rep_full = make_synthetic_report(
        BenchmarkHostPlatform::LinuxX86_64,
        Some(hw),
        &["bench_01", "bench_02"],
        None,
    )?;
    let rep_custom_unavail = make_synthetic_report(
        BenchmarkHostPlatform::WindowsX86_64,
        None,
        &["bench_01", "bench_02"],
        Some("Linux ELF upstream"),
    )?;
    let rep_null_unavail = make_synthetic_report(
        BenchmarkHostPlatform::MacOsAarch64,
        None,
        &["bench_01", "bench_02"],
        Some("not installed"),
    )?;
    let rep_empty = make_synthetic_report(BenchmarkHostPlatform::Other, None, &[], None)?;

    for rep in [
        &rep_full,
        &rep_custom_unavail,
        &rep_null_unavail,
        &rep_empty,
    ] {
        let json = render_benchmark_json(rep);
        let parsed = parse_benchmark_report_json("rt.json", &json)?;
        check(
            &parsed == rep,
            "lossless BenchmarkSuiteReport JSON roundtrip",
        )?;
    }

    exercise_report_json_schema_errors()?;
    exercise_alignment_and_merge_execution()
}

/// Audits all `.cob` files in `benchmarks/suite/` for clean-room SPDX headers and GCC `gcobol` (`<= 37`-digit) portability.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn benchmark_suite_dialect_portability_audit() -> Result<()> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let suite_dir = manifest_dir.join("../../benchmarks/suite");
    let fs = StdBenchmarkFs;
    let files = fs.list_cob_files_sorted(&suite_dir)?;
    check(files.len() == 12, "benchmarks/suite contains 12 workloads")?;

    for path in &files {
        let src = fs.read_to_string(path)?;
        check(
            src.contains("SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception")
                && src.contains("IDENTIFICATION DIVISION.")
                && src.contains("PROGRAM-ID.")
                && src.contains("STOP RUN.")
                && !src.contains("9(38)")
                && !src.contains("S9(30)V9(8)"),
            "workload clean-room header and <= 37-digit gcobol compatibility",
        )?;
    }
    Ok(())
}

/// Tests `gzip_size.rs` CRC-32, empty/byte-aligned bit flushing, high literals, and LZ77 distance/length buckets.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn gzip_size_compressor_and_crc32_cover_all_branches() -> Result<()> {
    check(
        compute_gzip_crc32(b"123456789") == 0xCBF4_3926,
        "IEEE 802.3 CRC-32 check value",
    )?;
    let empty_gz = gzip_compress_bytes(b"");
    check(
        empty_gz.get(..3) == Some(&[0x1F, 0x8B, 0x08][..]) && empty_gz.len() >= 18,
        "empty gzip header and non-zero bit_len flush",
    )?;

    // 3 block-header bits + 6 * 9-bit high literals (>= 144) + 7 EOB bits = 64 bits -> `bit_len == 0` in `finish_gzip`!
    let aligned_high = [0x90_u8, 0x91, 0x92, 0x93, 0x94, 0x95];
    let aligned_gz = gzip_compress_bytes(&aligned_high);
    check(
        aligned_gz.len() == 10 + 8 + 8,
        "exact 64-bit DEFLATE payload with bit_len == 0",
    )?;

    let mut payload = Vec::with_capacity(68_000);
    payload.extend_from_slice(b"DIST_FAR_");
    payload.extend(core::iter::repeat_n(0_u8, 33_000)); // zeroes only touch slot 0, preserving `head[slot("DIS")] == 0`
    payload.extend_from_slice(b"DIST_FAR_"); // same trigram at exact distance 33_009 > 32_768 (`dist <= 32_768` -> false!)
    payload.extend_from_slice(b"ABC1_ABC2_"); // 3-byte match (`mlen < 4`)
    payload.extend_from_slice(b"QUAD_1_QUAD_2_"); // 4-byte match (`extra_bits == 0` -> `write_lsb(_, 0)`)
    let pat200 = [b'X'; 200];
    payload.extend_from_slice(&pat200);
    payload.push(b'!');
    payload.extend_from_slice(&pat200); // 200-byte match (`sym >= 280` + `extra_bits == 5`)
    payload.push(b'?');
    payload.extend(core::iter::repeat_n(b'Z', 600)); // 258-byte max match cap
    for idx in 0_u32..32_900_u32 {
        let [b0, b1, ..] = idx.to_le_bytes();
        payload.push(b0.wrapping_add(1));
        payload.push(b1 ^ 0x5A);
        if payload.len() >= 33_500 {
            break;
        }
    }
    payload.extend_from_slice(b"DIST_FAR_"); // same trigram at distance > 32_768
    payload.extend_from_slice(b"TAIL_MATCH_TAIL_MATCH"); // 10-byte match right at EOF (`sub` hits `trigram_hash_slot == None`)
    let sz = measure_gzip_compressed_size(&payload);
    check(
        sz.as_u64() > 20 && sz.as_u64() < u64::try_from(payload.len()).unwrap_or(u64::MAX),
        "LZ77 gzip compression shrinks repetitive buffer",
    )
}

/// Tests `Wasm32Wasip1` domain methods, `all-six`, WASM CLI flags, Markdown sub-table, and JSON schema branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_domain_cli_and_report_io_cover_all_branches() -> Result<()> {
    check(
        ByteSize::parse_positive_str("4096", "--max-wasm-oz-bytes")?.as_u64() == 4096
            && ByteSize::parse_positive_str("nope", "--max-wasm-oz-bytes").is_err()
            && ByteSize::parse_positive_str("0", "--max-wasm-oz-bytes").is_err(),
        "ByteSize::parse_positive_str branches",
    )?;
    let wp = BenchmarkHostPlatform::Wasm32Wasip1;
    check(
        BenchmarkHostPlatform::detect("wasi", "wasm32") == wp
            && BenchmarkHostPlatform::detect("wasm", "wasm32") == wp
            && BenchmarkHostPlatform::detect("wasi", "x86_64") == BenchmarkHostPlatform::Other
            && wp.slug() == "wasm32-wasip1"
            && wp.display_name() == "WebAssembly (WASI / Wasmtime)"
            && wp.target_triple() == "wasm32-wasip1"
            && BenchmarkHostPlatform::parse_token("wasm32-wasip1")? == wp
            && RequiredPlatformSet::parse_csv("all-six")? == RequiredPlatformSet::six_ci_targets()
            && RequiredPlatformSet::six_ci_targets().platforms().len() == 6,
        "Wasm32Wasip1 platform & all-six branches",
    )?;

    let cwd = Path::new("/repo");
    let parsed = parse_benchmark_cli(
        &cli_vec(&[
            "--wasm-mode",
            "required",
            "--wasmtime-bin",
            "bin/wasmtime",
            "--platform",
            "wasm32-wasip1",
            "--require-wasm-o3-not-slower-than-o2-pct",
            "5.0",
            "--max-wasm-oz-bytes",
            "524288",
        ]),
        cwd,
    )?;
    check(
        matches!(parsed, BenchmarkCliCommand::Execute(_)),
        "WASM CLI flags parse",
    )?;
    for bad in [
        &["--wasm-mode", "bogus"][..],
        &["--wasmtime-bin", ""],
        &["--require-wasm-o3-not-slower-than-o2-pct", "-1.0"],
        &["--max-wasm-oz-bytes", "0"],
        &["--max-wasm-oz-bytes", "abc"],
    ] {
        check(
            parse_benchmark_cli(&cli_vec(bad), cwd).is_err(),
            "bad WASM CLI rejected",
        )?;
    }

    let mut rep = make_synthetic_report(wp, None, &["bench_01", "bench_02"], None)?;
    if let Some(first_row) = rep.rows.first_mut() {
        first_row.wasm = Some(sample_wasm_metrics(20_000, 15_000, 10_000, 48_000));
    }
    let meta = BenchmarkTableMeta {
        platform: wp,
        coblang_version: &rep.coblang_version,
        cobc_header: &rep.cobc_header,
        gcobol_header: &rep.gcobol_header,
    };
    rep.rendered_table = render_benchmark_table_with_meta(&rep.rows, &meta);
    check(
        rep.rendered_table.contains("Cranelift AOT (`.cwasm`)"),
        "WASM sub-table rendered",
    )?;
    let json = render_benchmark_json(&rep);
    let roundtrip = parse_benchmark_report_json("wasm_rt.json", &json)?;
    check(
        roundtrip == rep,
        "lossless WASM BenchmarkSuiteReport roundtrip",
    )?;

    exercise_wasm_report_json_schema_errors()
}

/// Tests `effective_wasm_mode`, `build_wasmtime_bench_run_args`, and `resolve_wasm_toolchain` missing/inactive branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_toolchain_resolution_missing_and_inactive_branches() -> Result<()> {
    let BenchmarkCliCommand::Execute(wasm_plat_default) = parse_benchmark_cli(
        &cli_vec(&["--platform", "wasm32-wasip1", "--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    check(
        wasm_plat_default.wasm_mode == CompilerAvailabilityMode::Required,
        "--platform wasm32-wasip1 defaults wasm_mode to Required",
    )?;

    let BenchmarkCliCommand::Execute(mut base_args) = parse_benchmark_cli(
        &cli_vec(&["--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    check(
        effective_wasm_mode(&base_args, BenchmarkHostPlatform::Wasm32Wasip1)
            == CompilerAvailabilityMode::Required
            && effective_wasm_mode(&base_args, BenchmarkHostPlatform::LinuxX86_64)
                == CompilerAvailabilityMode::AutoDetect,
        "effective_wasm_mode auto promotion",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::Disabled;
    check(
        effective_wasm_mode(&base_args, BenchmarkHostPlatform::Wasm32Wasip1)
            == CompilerAvailabilityMode::Disabled,
        "effective_wasm_mode respects Disabled",
    )?;
    check(
        !build_wasmtime_bench_run_args("a.wasm", false)
            .contains(&String::from("--allow-precompiled"))
            && build_wasmtime_bench_run_args("a.cwasm", true)
                .contains(&String::from("--allow-precompiled")),
        "build_wasmtime_bench_run_args precompiled flag",
    )?;

    let vfs = InMemoryBenchmarkFs::new();
    let runner = RecordedProcessRunner::new();
    let empty_env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());

    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )? == ResolvedWasmToolchain::Inactive,
        "Disabled -> Inactive",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )? == ResolvedWasmToolchain::Inactive,
        "AutoDetect missing -> Inactive",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::Required;
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "Required missing -> Err",
    )?;
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    base_args.wasmtime_bin = Some(PathBuf::from("/bin/missing_wt"));
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "AutoDetect explicit missing -> Err",
    )
}

/// Tests `resolve_wasm_toolchain` version-calibration & `wasm-opt` probe branches plus `verify_regression_ratchets` WASM ceilings.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_toolchain_calibration_and_ratchets_cover_all_branches() -> Result<()> {
    let BenchmarkCliCommand::Execute(mut base_args) = parse_benchmark_cli(
        &cli_vec(&["--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    base_args.wasm_mode = CompilerAvailabilityMode::AutoDetect;
    let vfs = InMemoryBenchmarkFs::new();
    let runner = RecordedProcessRunner::new();
    let empty_env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());

    vfs.add_executable("/bin/wasmtime");
    vfs.add_executable("/bin/wasmtime.exe");
    base_args.wasmtime_bin = Some(PathBuf::from("/bin/wasmtime"));
    runner.push_raw(Ok(BenchCommandOutput {
        exit_code: Some(1),
        stdout: Vec::new(),
        stderr: b"err".to_vec(),
        timeout_state: ProcessTimeoutState::CompletedWithinLimit,
    }));
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "wasmtime --version exit 1 -> Err",
    )?;
    runner.push_ok(b"   \n");
    check(
        resolve_wasm_toolchain(
            &base_args,
            BenchmarkHostPlatform::LinuxX86_64,
            &[],
            &empty_env,
            &vfs,
            &runner,
        )
        .is_err(),
        "wasmtime --version empty -> Err",
    )?;
    base_args.wasmtime_bin = None;
    runner.push_ok(b"wasmtime 29.0.1\n");
    let act_no_opt = resolve_wasm_toolchain(
        &base_args,
        BenchmarkHostPlatform::LinuxX86_64,
        &[],
        &empty_env,
        &vfs,
        &runner,
    )?;
    check(
        matches!(
            act_no_opt,
            ResolvedWasmToolchain::Active {
                has_wasm_opt: false,
                ..
            }
        ),
        "Active without wasm-opt",
    )?;
    vfs.add_executable("/bin/wasm-opt");
    vfs.add_executable("/bin/wasm-opt.exe");
    runner.push_ok(b"wasmtime 29.0.1\n");
    let act_opt = resolve_wasm_toolchain(
        &base_args,
        BenchmarkHostPlatform::LinuxX86_64,
        &[],
        &empty_env,
        &vfs,
        &runner,
    )?;
    check(
        matches!(
            act_opt,
            ResolvedWasmToolchain::Active {
                has_wasm_opt: true,
                ..
            }
        ),
        "Active with wasm-opt",
    )?;

    exercise_wasm_ratchet_branches(&base_args)
}

/// Tests `measure_wasm_workload` parity failures and primary (`wasm32-wasip1`) suite execution.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_benchmark_primary_suite_and_parity_errors_cover_all_branches() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    for bin in [
        "/bin/coblang",
        "/bin/coblang.exe",
        "/bin/hyperfine",
        "/bin/hyperfine.exe",
        "/bin/wasmtime",
        "/bin/wasmtime.exe",
        "/bin/wasm-opt",
        "/bin/wasm-opt.exe",
    ] {
        vfs.add_executable(bin);
    }
    vfs.put_file(
        Path::new("/repo/suite/w1.cob"),
        b"IDENTIFICATION DIVISION.\nPROGRAM-ID. W1.\nSTOP RUN.\n",
    );
    seed_wasm_workload_vfs(&vfs, Path::new("/repo/work/w1"));

    let BenchmarkCliCommand::Execute(mut args) = parse_benchmark_cli(
        &cli_vec(&[
            "--suite-dir",
            "suite",
            "--work-dir",
            "work",
            "--update-mode",
            "print-only",
            "--cobc-mode",
            "disabled",
            "--gcobol-mode",
            "disabled",
            "--platform",
            "wasm32-wasip1",
            "--wasm-mode",
            "disabled",
        ]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let runner = RecordedProcessRunner::new();

    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    check(
        matches!(
            run_benchmark_suite(&args, &env, &vfs, &runner),
            Err(CoblangError::BenchmarkToolMissing { .. })
        ),
        "wasm32-wasip1 with disabled wasm_mode rejected",
    )?;
    exercise_wasm_workload_parity_errors(&args, &vfs, &runner)?;

    args.wasm_mode = CompilerAvailabilityMode::Required;
    runner.clear();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"wasmtime 29.0.1\n");
    for _ in 0..4 {
        runner.push_ok(b"");
        runner.push_ok(b"OK\n");
    }
    for _ in 0..5 {
        runner.push_ok(b"");
    }
    let rep_primary = run_benchmark_suite(&args, &env, &vfs, &runner)?;
    check(
        rep_primary.rows.first().is_some_and(|r| r.wasm.is_some()),
        "primary wasm32-wasip1 suite succeeded",
    )
}

/// Tests companion `--wasm-mode` execution attached to a native host benchmark platform run.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn wasm_benchmark_companion_host_suite_execution_covers_all_branches() -> Result<()> {
    let vfs = InMemoryBenchmarkFs::new();
    for bin in [
        "/bin/coblang",
        "/bin/coblang.exe",
        "/bin/hyperfine",
        "/bin/hyperfine.exe",
        "/bin/wasmtime",
        "/bin/wasmtime.exe",
        "/bin/wasm-opt",
        "/bin/wasm-opt.exe",
    ] {
        vfs.add_executable(bin);
    }
    vfs.put_file(
        Path::new("/repo/suite/w1.cob"),
        b"IDENTIFICATION DIVISION.\nPROGRAM-ID. W1.\nSTOP RUN.\n",
    );
    seed_wasm_workload_vfs(&vfs, Path::new("/repo/work/w1"));
    let o2_native = Path::new("/repo/work/w1/slot_coblang_o2");
    let o3_native = Path::new("/repo/work/w1/slot_coblang_o3");
    vfs.put_file(&o2_native.join(CoblangOptSlot::O2.exe_name()), b"ELF_O2");
    vfs.put_file(
        &o2_native.join(CoblangOptSlot::O2.compile_json_name()),
        SAMPLE_HF_V2_JSON,
    );
    vfs.put_file(
        &o2_native.join(CoblangOptSlot::O2.run_json_name()),
        SAMPLE_HF_V2_JSON,
    );
    vfs.put_file(&o3_native.join(CoblangOptSlot::O3.exe_name()), b"ELF_O3");
    vfs.put_file(
        &o3_native.join(CoblangOptSlot::O3.compile_json_name()),
        SAMPLE_HF_V2_JSON,
    );
    vfs.put_file(
        &o3_native.join(CoblangOptSlot::O3.run_json_name()),
        SAMPLE_HF_V2_JSON,
    );

    let BenchmarkCliCommand::Execute(args) = parse_benchmark_cli(
        &cli_vec(&[
            "--suite-dir",
            "suite",
            "--work-dir",
            "work",
            "--update-mode",
            "print-only",
            "--cobc-mode",
            "disabled",
            "--gcobol-mode",
            "disabled",
            "--platform",
            "linux-x86_64",
            "--wasm-mode",
            "required",
        ]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute");
    };
    let env = ToolSearchEnv::from_raw_parts(None, Some(OsStr::new("/bin")), Vec::new());
    let runner = RecordedProcessRunner::new();
    runner.push_ok(b"coblang 0.0.2 [MLIR/LLVM 20]\n");
    runner.push_ok(b"wasmtime 29.0.1\n");
    for _ in 0..2 {
        runner.push_ok(b"");
        runner.push_ok(b"OK\n");
    }
    for _ in 0..4 {
        runner.push_ok(b"");
    }
    for _ in 0..4 {
        runner.push_ok(b"");
        runner.push_ok(b"OK\n");
    }
    for _ in 0..5 {
        runner.push_ok(b"");
    }
    let rep_comp = run_benchmark_suite(&args, &env, &vfs, &runner)?;
    check(
        rep_comp.rows.first().is_some_and(|r| r.wasm.is_some()),
        "companion wasm suite succeeded",
    )
}

/// Verifies `--tier=enterprise` CLI parsing, generator invariants (`250k`-LOC, `ISAM` WAL, `SORT` spill),
/// companion copybook staging, `COB_SORT_MEMORY=4194304` propagation, and telemetry Markdown rendering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn enterprise_tier_stress_suite_and_telemetry_coverage() -> Result<()> {
    assert_value_traits(
        &BenchmarkSuiteTier::default(),
        &BenchmarkSuiteTier::Enterprise,
    )?;
    check(
        BenchmarkSuiteTier::Standard.as_str() == "standard"
            && BenchmarkSuiteTier::Enterprise.as_str() == "enterprise",
        "tier canonical tokens",
    )?;
    check(
        BenchmarkSuiteTier::parse_token(" STANDARD ")? == BenchmarkSuiteTier::Standard
            && BenchmarkSuiteTier::parse_token("Enterprise")? == BenchmarkSuiteTier::Enterprise
            && BenchmarkSuiteTier::parse_token("unknown").is_err(),
        "tier parse_token branches",
    )?;

    check(
        EnterpriseLocTarget::try_new(MIN_ENTERPRISE_LOC_TARGET - 1).is_err()
            && EnterpriseLocTarget::try_new(MAX_ENTERPRISE_LOC_TARGET + 1).is_err(),
        "EnterpriseLocTarget out-of-range rejection",
    )?;
    let small_loc = EnterpriseLocTarget::try_new(MIN_ENTERPRISE_LOC_TARGET)?;
    assert_value_traits(&small_loc, &EnterpriseLocTarget::DEFAULT_250K)?;
    check(
        EnterpriseLocTarget::DEFAULT_250K.get() == 250_000,
        "default 250k LOC target",
    )?;

    let (s01_cob, comps, exp_loc) =
        generate_stress_01_copybook_batch(EnterpriseLocTarget::DEFAULT_250K);
    check(
        exp_loc >= 250_000 && comps.len() == 2 && s01_cob.contains("COPY ent_mid REPLACING"),
        "250k LOC copybook generator",
    )?;
    if let (Some(c0), Some(c1)) = (comps.first(), comps.get(1)) {
        assert_value_traits(c0, c1)?;
    }

    let s02_cob = generate_stress_02_multiprocess_isam_wal();
    let s03_cob = generate_stress_03_external_sort_spill();
    check(
        s02_cob.contains("LOCK MODE IS AUTOMATIC")
            && s03_cob.contains("SORT WORK-SORT")
            && ENTERPRISE_SORT_MEMORY_BYTES == "4194304",
        "stress_02 and stress_03 generators",
    )?;

    check(
        compute_loc_per_second(250_000, Microseconds::from_raw(500_000)) == 500_000
            && compute_loc_per_second(1_000, Microseconds::ZERO) == 1_000_000_000,
        "compute_loc_per_second normal and zero-duration clamp",
    )?;
    check(
        format_self_exe_env_value("workload_o2.exe", TargetOsFamily::Windows)
            == ".\\workload_o2.exe"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::Linux) == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::MacOs) == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::Wasi) == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::WasmFreestanding)
                == "./workload_o2"
            && format_self_exe_env_value("workload_o2", TargetOsFamily::OtherUnix)
                == "./workload_o2",
        "format_self_exe_env_value OS branches",
    )?;
    check(
        format_peak_rss_cell(ByteSize::ZERO) == "N/A"
            && format_peak_rss_cell(ByteSize::from_raw(4 * 1024 * 1024)) == "4.0 MiB",
        "format_peak_rss_cell zero and non-zero branches",
    )?;

    let BenchmarkCliCommand::Execute(parsed_eq) = parse_benchmark_cli(
        &cli_vec(&["--tier=enterprise", "--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute for --tier=enterprise");
    };
    let BenchmarkCliCommand::Execute(parsed_sp) = parse_benchmark_cli(
        &cli_vec(&["--tier", "standard", "--update-mode", "print-only"]),
        Path::new("/repo"),
    )?
    else {
        return check(false, "expected Execute for --tier standard");
    };
    check(
        parsed_eq.tier == BenchmarkSuiteTier::Enterprise
            && parsed_sp.tier == BenchmarkSuiteTier::Standard
            && parse_benchmark_cli(&cli_vec(&["--tier=invalid"]), Path::new("/repo")).is_err(),
        "CLI --tier flag parsing",
    )?;

    exercise_enterprise_materialize_faults(small_loc)?;
    exercise_enterprise_suite_runner_and_markdown()
}
