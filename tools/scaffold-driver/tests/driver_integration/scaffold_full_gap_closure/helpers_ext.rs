//! Shared test helper functions `helpers_ext` for `scaffold_full_gap_closure`.

use super::*;

/// Exercises `_coblang_cfg/wasm_target.txt` `cobcrun` handling when `.wasm_objs` is empty.
///
/// # Arguments
///
/// * `tmp` - Parent sandbox directory.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if creating the empty sandbox or files fails.
///
/// # Panics
///
/// Panics if missing-module diagnostics or direct `.wasm` fallback assertions fail.
pub(super) fn exercise_wasm_empty_sandbox_cobcrun(
    tmp: &Path,
    env: &[(String, String)],
) -> Result<()> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let empty_objs_dir = tmp.join("empty_sandbox");
    std::fs::create_dir_all(empty_objs_dir.join("_coblang_cfg"))?;
    let mut env_no_host_rt = env.to_vec();
    env_no_host_rt.push((
        String::from("COBLANG_RT_LIB_DIR"),
        empty_objs_dir.join("no_host_rt").display().to_string(),
    ));
    for cfg_body in ["", "   \n", "wasm32-wasip1\n"] {
        std::fs::write(
            empty_objs_dir.join("_coblang_cfg").join("wasm_target.txt"),
            cfg_body.as_bytes(),
        )?;
        err.clear();
        let rc = execute_cobcrun_driver(
            &svec(&["-M", "MISSING_PRELOAD_E", "MISSING_E"]),
            &env_no_host_rt,
            &empty_objs_dir,
            &mut out,
            &mut err,
        );
        if cfg_body.trim() == "wasm32-wasip1" {
            let err_s = String::from_utf8_lossy(&err);
            assert_eq!(rc, 1);
            assert!(err_s.contains("preloading of 'MISSING_PRELOAD_E' failed"));
            assert!(err_s.contains("module 'MISSING_E' not found"));
        }
    }
    std::fs::write(empty_objs_dir.join("DIRECT_E.so"), MIN_REACTOR_WASM)?;
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["DIRECT_E"]),
            env,
            &empty_objs_dir,
            &mut out,
            &mut err,
        ),
        0
    );
    Ok(())
}

/// Exercises `_coblang_cfg/wasm_target.txt` staged `.wasm_objs` `cobcrun` linking and execution branches.
///
/// # Arguments
///
/// * `tmp` - Active sandbox directory containing `.wasm_objs`.
/// * `sys_s` - Fake WASI sysroot path string.
/// * `env` - Mock `(KEY, VALUE)` toolchain overrides.
///
/// # Errors
///
/// Returns `CoblangError::Io` if staging `_coblang_cfg` files or permissions fails.
///
/// # Panics
///
/// Panics if any staged `cobcrun` exit code assertion fails.
pub(super) fn exercise_wasm_staged_cobcrun(
    tmp: &Path,
    sys_s: &str,
    env: &[(String, String)],
) -> Result<()> {
    exercise_wasm_empty_sandbox_cobcrun(tmp, env)?;
    let mut out = Vec::new();
    let mut err = Vec::new();

    std::fs::create_dir_all(tmp.join("_coblang_cfg"))?;
    std::fs::write(
        tmp.join("_coblang_cfg").join("wasm_target.txt"),
        b"wasm32-wasip1\n",
    )?;
    assert_eq!(
        execute_cobcrun_driver(&svec(&["NO_SUCH_MOD"]), env, tmp, &mut out, &mut err),
        1
    );

    std::fs::write(tmp.join("MOD1.so"), MIN_REACTOR_WASM)?;
    let mut env_pl = env.to_vec();
    env_pl.push((
        String::from("COB_PRE_LOAD"),
        String::from("MOD1::MISSING_PL;MOD1"),
    ));

    set_unix_mode(&tmp.join("_coblang_cfg"), 0o555)?;
    let _ro_rc = execute_cobcrun_driver(
        &svec(&["-M", "MOD1", "GAPPROG"]),
        &env_pl,
        tmp,
        &mut out,
        &mut err,
    );
    set_unix_mode(&tmp.join("_coblang_cfg"), 0o755)?;

    let fail_ld = tmp.join("fail_cobcrun_ld");
    write_exec_script(&fail_ld, "#!/bin/sh\nexit 1\n")?;
    let mut env_fail_ld = env_pl.clone();
    env_fail_ld.push((
        String::from("COBLANG_WASM_LD"),
        fail_ld.display().to_string(),
    ));
    let _fail_ld_rc =
        execute_cobcrun_driver(&svec(&["MOD1"]), &env_fail_ld, tmp, &mut out, &mut err);

    std::fs::write(
        tmp.join("_coblang_cfg").join("wasm_target.txt"),
        format!("wasm32-wasip1\n{sys_s}\n").as_bytes(),
    )?;
    assert_eq!(
        execute_cobcrun_driver(&svec(&["MOD1"]), env, tmp, &mut out, &mut err),
        0
    );
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["-M", ".", "GAPPROG"]),
            &env_pl,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );

    let mut env_with_lib = env_pl.clone();
    env_with_lib.push((String::from("COB_LIBRARY_PATH"), String::from(".")));
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["-M", ".", "GAPPROG"]),
            &env_with_lib,
            tmp,
            &mut out,
            &mut err
        ),
        0
    );

    let mut env_no_wt = env_pl;
    env_no_wt.push((
        String::from("COBLANG_WASMTIME"),
        String::from("/nonexistent_wt_cobcrun"),
    ));
    assert_eq!(
        execute_cobcrun_driver(
            &svec(&["-M", ".", "GAPPROG"]),
            &env_no_wt,
            tmp,
            &mut out,
            &mut err
        ),
        1
    );
    Ok(())
}
