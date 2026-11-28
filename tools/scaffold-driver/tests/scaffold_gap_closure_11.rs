//! Targeted 100.00% function, line, and branch gap-closure tests for `coblang-scaffold-driver`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{DriverFlavor, Result};
use coblang_scaffold_driver::{execute_compiler_driver, execute_compiler_driver_typed};

/// Line-feed character (`0x0A`).
const LF: char = '\u{000a}';

/// Closes remaining CLI flag (`--debug`, `-fec=data`, `-fdump=*`, `-ffast-compare`) and codegen
/// `frontend_source_to_hir` `?` error propagation branches in `pipeline.rs`.
#[test]
fn close_pipeline_fdump_fast_compare_and_codegen_frontend_err() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-scaf-gap11-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;

    let src = format!(
        "       IDENTIFICATION DIVISION.{LF}       PROGRAM-ID. GAP11.{LF}       PROCEDURE DIVISION.{LF}           STOP RUN.{LF}"
    );
    std::fs::write(tmp.join("gap11.cob"), src.as_bytes())?;

    let args: Vec<String> = [
        "-fsyntax-only",
        "--debug",
        "-fec=data",
        "-fno-ec=data-incompatible",
        "-fno-dump=ws",
        "-fdump=",
        "-fno-dump=ws,",
        "-fdump=ws,,ls",
        "-fno-dump=ls",
        "-fno-dump=ws",
        "-fdump=ws,all",
        "-fno-fast-compare",
        "-ffast-compare",
        "gap11.cob",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc = execute_compiler_driver(DriverFlavor::Cobc, &args, &[], &tmp, &mut out, &mut err);
    assert_eq!(rc, 0, "err={}", String::from_utf8_lossy(&err));

    let d_cob_args = vec![
        String::from("-fsyntax-only"),
        String::from("-D"),
        String::from("gap11.cob"),
    ];
    let rc_dcob = execute_compiler_driver(
        DriverFlavor::Cobc,
        &d_cob_args,
        &[],
        &tmp,
        &mut out,
        &mut err,
    );
    assert_eq!(rc_dcob, 0, "err={}", String::from_utf8_lossy(&err));

    // Trigger `frontend_source_to_hir(...) ?` inside `run_codegen_mode` (`-c`) via an unwritable `-t=` listing path.
    let err_args = vec![
        String::from("-c"),
        String::from("-t=no_such_subdir_gap11/out.lst"),
        String::from("gap11.cob"),
    ];
    assert!(
        execute_compiler_driver_typed(DriverFlavor::Cobc, &err_args, &[], &tmp, &mut out, &mut err)
            .is_err()
    );

    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}
