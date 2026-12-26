//! Integration tests for `nist85_import` (nist85 import).

use std::collections::BTreeMap;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use coblang_common::{CoblangError, NistModule, Result, TestOutcome, encode_manifest_bundle};
use coblang_test_importer::nist85::{
    Exec85Config, build_nist_manifests_from_archive, extract_newcob_from_str, import_nist85_suite,
    nist_program_extra_flags, parse_exec85_config, parse_module_baseline, preprocess_exec85_lines,
};
use coblang_test_runner::capabilities::HostCapabilities;
#[cfg(unix)]
use coblang_test_runner::cli::resolve_oracle_backend;
#[cfg(unix)]
use coblang_test_runner::engine::execute_single_test;
use coblang_test_runner::engine::{
    CompilerBackend, RunnerConfig, SandboxRetention, execute_suite_parallel,
};

/// Exercises `EXEC85` config parsing, col-7 optional switches, `XXXX` substitution, and error cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn exec85_preprocessor_and_error_branches() -> Result<()> {
    let conf = r#"
*KILL-DELETIONS
X-00173 OUTFILE.
X-00273 "PLAIN"
X-04873 "custom_alt"
X-04873 "../copyalt"
X-ABC73 BADNUM
X-BAD
*BEGIN-UPDATE
000010       * ORPHAN SEQ BEFORE START
ab
*START
*START P1
000050       * INSERTED BEFORE
000200       * REPLACED LINE
009900       * INSERTED AT TAIL
ignored non-seq
*END-UPDATE
"#;
    let empty_start =
        parse_exec85_config("*BEGIN-UPDATE\u{000a}*START \u{0020}\u{000a}*END-UPDATE\u{000a}");
    assert!(empty_start.updates.is_empty());
    let mut cfg = parse_exec85_config(conf);
    assert!(cfg.kill_deletions);
    assert_eq!(
        cfg.x_cards.get(&48).map(String::as_str),
        Some(r#""copyalt""#)
    );
    let non_queue_cfg = parse_exec85_config(
        "X-03873 \"OTHER1\"\nX-03973 \"OTHER2\"\nX-04073 \"OTHER3\"\nX-04173 \"OTHER4\"\n",
    );
    assert_eq!(
        non_queue_cfg.x_cards.get(&38).map(String::as_str),
        Some(r#""OTHER1""#)
    );
    assert_eq!(
        non_queue_cfg.x_cards.get(&41).map(String::as_str),
        Some(r#""OTHER4""#)
    );

    let raw_lines = vec![
        String::from("short"),
        String::from("000100A    DISPLAY 'SELECTED SWITCH A'."),
        String::from("000150Z    DISPLAY 'DELETED SWITCH Z'."),
        String::from("000200     ORIGINAL LINE."),
        String::from("000300     XXXXX001 "),
        String::from(
            "000400     XXXXX002.                                                    SEQ80",
        ),
        String::from("000500     XXXXX999."),
        String::from("000550     XXXXXABC."),
        String::from("NONSEQ line"),
    ];
    let killed = preprocess_exec85_lines(&raw_lines, "P1", &cfg);
    assert!(killed.contains("INSERTED BEFORE"));
    assert!(killed.contains("REPLACED LINE"));
    assert!(killed.contains("INSERTED AT TAIL"));
    assert!(!killed.contains("DELETED SWITCH Z"));
    assert!(killed.contains("OUTFILE "));
    assert!(killed.contains(r#""PLAIN"."#));

    cfg.kill_deletions = false;
    let commented = preprocess_exec85_lines(
        &[
            String::from("000100Z"),
            String::from("000200Z   BODY"),
            String::from("000300     XXXXX001."),
            String::from("000400     XXXXX002 "),
        ],
        "NONE",
        &cfg,
    );
    assert!(commented.contains("000100*"));
    assert!(commented.contains("000200*Z"));
    assert_eq!(
        nist_program_extra_flags("IC115A"),
        vec![String::from("-Wno-goto-section")]
    );
    for &d in coblang_common::Dialect::ALL {
        let mapped = coblang_test_importer::taxonomy::map_dialect_tag(d);
        if matches!(
            d,
            coblang_common::Dialect::Default
                | coblang_common::Dialect::Bs2000
                | coblang_common::Dialect::Acu
                | coblang_common::Dialect::XOpen
        ) {
            assert_eq!(mapped, None);
        } else {
            assert!(mapped.is_some());
        }
    }

    exercise_nist_parse_errors()
}

/// Exercises malformed `newcob.val` and `<MOD>.txt` error branches.
///
/// # Errors
///
/// Returns `CoblangError` if `extract_newcob_from_str`, `create_dir_all` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_nist_parse_errors() -> Result<()> {
    let empty_cfg = Exec85Config {
        kill_deletions: true,
        x_cards: BTreeMap::new(),
        updates: BTreeMap::new(),
    };
    assert!(extract_newcob_from_str("no headers here\u{000a}", &empty_cfg).is_err());

    let synthetic_val = r"*HEADER,COBOL,
*END-OF,
*HEADER,UNKNOWN,XX101A
*END-OF,XX101A
*HEADER,COBOL,Z,SUBRTN,ZSUB
*END-OF,ZSUB
*HEADER,COBOL,ZZ101A,SUBRTN,ZZSUB
*END-OF,ZZSUB
*HEADER,CLBRY,CPY1
000100     COPYLINE.
*HEADER,CLBRY,CPY1
000100     DUP.
";
    let arch = extract_newcob_from_str(synthetic_val, &empty_cfg)?;
    assert_eq!(arch.copybooks.len(), 1);

    for bad_row in [
        "NC101A.CBL 1 1 OK\u{000a}",
        "NC101A.CBL x 1 0 0 0 OK\u{000a}",
        "NC101A.CBL 1 x 0 0 0 OK\u{000a}",
        "NC101A.CBL 1 1 0 x 0 OK\u{000a}",
        "NC101A.CBL 1 1 0 0 x OK\u{000a}",
    ] {
        assert!(parse_module_baseline(bad_row, "NC.txt").is_err());
    }

    let tmp = std::env::temp_dir().join(format!("coblang-nist-err-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    std::fs::write(tmp.join("NC.txt"), "MISSING.CBL 1 1 0 0 0 OK\u{000a}")?;
    assert!(build_nist_manifests_from_archive(&arch, &tmp).is_err());

    let mut sub_arch = arch;
    let min_cob = String::from("000100 IDENTIFICATION DIVISION.\n000200 PROGRAM-ID. P1.\n");
    sub_arch
        .programs
        .insert(String::from("ORPHAN.SUB"), (1, min_cob.clone()));
    sub_arch
        .programs
        .insert(String::from("NOPAR.SUB"), (2, min_cob.clone()));
    sub_arch
        .sub_parents
        .insert(String::from("NOPAR.SUB"), String::from("MISSING_P"));
    sub_arch
        .programs
        .insert(String::from("RW101A.CBL"), (3, min_cob.clone()));
    sub_arch
        .programs
        .insert(String::from("RWSUB1.SUB"), (4, min_cob.clone()));
    sub_arch
        .sub_parents
        .insert(String::from("RWSUB1.SUB"), String::from("RW101A"));
    sub_arch.attached_subs.insert(
        String::from("RW101A"),
        vec![(String::from("RWSUB1.SUB"), min_cob)],
    );
    for &m in NistModule::ALL {
        let content = match m {
            NistModule::Nc => "ORPHAN.SUB 1 1 0 0 0 OK\nNOPAR.SUB 1 1 0 0 0 OK\n",
            NistModule::Rw => "RWSUB1.SUB 1 1 0 0 0 OK\n",
            _ => "",
        };
        std::fs::write(tmp.join(format!("{}.txt", m.code())), content)?;
    }
    let built = build_nist_manifests_from_archive(&sub_arch, &tmp)?;
    assert_eq!(built.get(&NistModule::Nc).map(Vec::len), Some(2));
    assert_eq!(built.get(&NistModule::Rw).map(Vec::len), Some(1));

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

/// Imports all 13 NIST CCVS-85 modules (`NC`..`CM`), dry-runs all 435 programs, and verifies `NC101A`, `SM101A`, and `IC101A` live on `cobc`!
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn import_all_12_nist_modules_and_verify_cobc_oracle() -> Result<()> {
    let _suite_guard = super::lock_full_import_suite();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let newcob_val = root.join(".upstream-cache/nist85/newcob.val");
    let cobol85_dir = root.join(".upstream-cache/gnucobol/tests/cobol85");

    let by_module = import_nist85_suite(&newcob_val, &cobol85_dir)?;
    assert_eq!(by_module.len(), 13);

    let expected_counts = [
        (NistModule::Nc, 95_usize),
        (NistModule::Sm, 17),
        (NistModule::Ic, 25),
        (NistModule::Sq, 85),
        (NistModule::Rl, 35),
        (NistModule::Ix, 42),
        (NistModule::St, 40),
        (NistModule::Sg, 13),
        (NistModule::Ob, 7),
        (NistModule::If, 45),
        (NistModule::Rw, 6),
        (NistModule::Db, 16),
        (NistModule::Cm, 9),
    ];
    let out_dir = std::env::temp_dir().join(format!("coblang-nist-bundles-{}", std::process::id()));
    std::fs::create_dir_all(&out_dir)?;

    let mut all_manifests = Vec::new();
    for (m, exp_len) in expected_counts {
        let list = by_module.get(&m).ok_or_else(|| CoblangError::InvalidCli {
            message: format!("missing module {}", m.code()),
        })?;
        assert_eq!(
            list.len(),
            exp_len,
            "count mismatch for module {}",
            m.code()
        );
        std::fs::write(
            out_dir.join(format!("{}.bundle", m.code())),
            encode_manifest_bundle(list),
        )?;
        all_manifests.extend(list.iter().cloned());
    }
    std::fs::remove_dir_all(&out_dir)?;
    assert_eq!(all_manifests.len(), 435);

    let scaf_cfg = RunnerConfig {
        backend: CompilerBackend::InProcessScaffold,
        sandbox_root: std::env::temp_dir().join("coblang-nist-dryrun"),
        sandbox_retention: SandboxRetention::CleanAlways,
        c_compiler: coblang_test_runner::process::default_host_c_compiler(),
        capabilities: HostCapabilities::detect_host(),
        jobs: 8,
    };
    let records = execute_suite_parallel(&all_manifests, &scaf_cfg)?;
    assert_eq!(records.len(), 435);
    for rec in &records {
        assert!(
            matches!(rec.outcome, TestOutcome::XFail | TestOutcome::Skip),
            "unexpected outcome {:?} on {}: {}",
            rec.outcome,
            rec.id,
            rec.detail
        );
    }

    #[cfg(unix)]
    {
        let oracle_cfg = RunnerConfig {
            backend: resolve_oracle_backend(Some("cobc"))?,
            sandbox_root: std::env::temp_dir().join("coblang-nist-oracle"),
            sandbox_retention: SandboxRetention::CleanAlways,
            c_compiler: PathBuf::from("clang"),
            capabilities: HostCapabilities::detect_host(),
            jobs: 1,
        };
        for (slot, m) in [
            (0, NistModule::Nc),
            (1, NistModule::Sm),
            (2, NistModule::Ic),
        ] {
            let target = by_module.get(&m).and_then(|v| v.first()).ok_or_else(|| {
                CoblangError::InvalidCli {
                    message: format!("missing first test in {}", m.code()),
                }
            })?;
            let res = execute_single_test(target, &oracle_cfg, slot)?;
            assert_eq!(
                res.outcome,
                TestOutcome::Pass,
                "oracle failed on {}: {}",
                res.id,
                res.detail
            );
        }
    }

    Ok(())
}

/// Verifies filesystem and malformed-baseline error propagation across `nist85.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if temporary fixture setup fails.
///
/// # Panics
///
/// Panics if any missing file or malformed baseline unexpectedly succeeds.
#[test]
fn nist85_io_and_baseline_error_propagation() -> Result<()> {
    use coblang_test_importer::nist85::extract_newcob_archive;

    let tmp = std::env::temp_dir().join(format!("coblang-nist-io-err-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;

    let empty_cfg = parse_exec85_config("");
    assert!(extract_newcob_archive(&tmp.join("missing.val"), &empty_cfg).is_err());
    assert!(import_nist85_suite(&tmp.join("missing.val"), &tmp).is_err());

    std::fs::write(tmp.join("EXEC85.conf.in"), "")?;
    assert!(import_nist85_suite(&tmp.join("missing.val"), &tmp).is_err());

    let empty_archive = extract_newcob_from_str("*HEADER,COBOL,DUMMY\n*END-OF-FILE\n", &empty_cfg)?;
    assert!(build_nist_manifests_from_archive(&empty_archive, &tmp).is_err());

    std::fs::write(tmp.join("NC.txt"), "NC101A.CBL bad 0 0 0 0 OK\n")?;
    assert!(build_nist_manifests_from_archive(&empty_archive, &tmp).is_err());

    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}
