//! Cohesive `cobcrun_loader_part2` submodule for `pipeline`.

use super::cobcrun_loader::{
    collect_sandbox_wasm_objs, prepare_wasm_shell_forwarded_args, wrap_wasm_executable_as_launcher,
};

use super::{LF, execute_compiler_driver, execute_compiler_driver_typed_with_stdin};

use crate::wasm_runtime::{WasmtimeInvocationPlan, execute_wasm_command_inherited};

use crate::parse_driver_args;

use coblang_common::{CobolExitCode, DriverFlavor, Result};

use std::io::{Read, Write};

use std::path::{Path, PathBuf};

/// Handles `_coblang_bin/cobc` (`--wasm-shell-wrapper <triple> <sysroot> <exec_script> [args...]`)
/// inside WebAssembly cross-target Autotest `.at` shell-driver sandboxes.
///
/// # Arguments
///
/// * `args` - Full CLI vector starting with `"--wasm-shell-wrapper"`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `stdin` - Standard input stream.
/// * `stdout` - Output stream.
/// * `stderr` - Error stream.
///
/// # Errors
///
/// Propagates CLI parse or filesystem wrapper errors.
pub(super) fn execute_wasm_shell_cobc_wrapper(
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<CobolExitCode> {
    let triple = args.get(1).map_or("wasm32-wasip1", String::as_str);
    let sysroot = args.get(2).map_or("", String::as_str);
    let exec_script = args.get(3).map_or("coblang-wasm-exec", String::as_str);
    let user_args = args.get(4..).unwrap_or(&[]);

    let is_info_only = user_args.is_empty()
        || parse_driver_args(DriverFlavor::Cobc, user_args)
            .is_ok_and(|probed| probed.query.is_some());
    if is_info_only {
        return execute_compiler_driver_typed_with_stdin(
            DriverFlavor::Cobc,
            user_args,
            env_vars,
            cwd,
            stdin,
            stdout,
            stderr,
        );
    }

    let mut forwarded = vec![format!("--target={triple}")];
    if !sysroot.is_empty() {
        forwarded.push(format!("--wasm-sysroot={sysroot}"));
    }
    let wrap_target = if let Ok(inv) = parse_driver_args(DriverFlavor::Cobc, user_args) {
        prepare_wasm_shell_forwarded_args(&inv, user_args, cwd, &mut forwarded)
    } else {
        forwarded.extend(user_args.iter().cloned());
        None
    };

    let code = execute_compiler_driver_typed_with_stdin(
        DriverFlavor::Cobc,
        &forwarded,
        env_vars,
        cwd,
        stdin,
        stdout,
        stderr,
    )?;
    if code == CobolExitCode::SUCCESS
        && let Some(exe_p) = wrap_target
    {
        wrap_wasm_executable_as_launcher(&exe_p, exec_script, triple, sysroot, user_args)?;
    }
    Ok(code)
}

/// Lazily relinks `wasm_path` when newer or additional `.wasm_objs/*.o` modules were compiled after `-x`.
///
/// # Arguments
///
/// * `wasm_s` - String path to `<exe>.__coblang.wasm`.
/// * `wasm_path` - Path to `<exe>.__coblang.wasm`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
pub(super) fn maybe_relink_wasm_shell_executable(
    wasm_s: &str,
    wasm_path: &Path,
    env_vars: &[(String, String)],
    cwd: &Path,
) {
    let relink_path = PathBuf::from(wasm_s.strip_suffix(".__coblang.wasm").map_or_else(
        || format!("{wasm_s}.relink"),
        |b| format!("{b}.__coblang.relink"),
    ));
    let Ok(relink_txt) = std::fs::read_to_string(&relink_path) else {
        return;
    };
    let Ok(wasm_mtime) = std::fs::metadata(wasm_path).and_then(|m| m.modified()) else {
        return;
    };
    let mut lines = relink_txt.lines();
    let triple = lines
        .next()
        .and_then(crate::wasm_runtime::rpc_hex_decode)
        .map_or_default(|b| String::from_utf8_lossy(&b).into_owned());
    let sysroot = lines
        .next()
        .and_then(crate::wasm_runtime::rpc_hex_decode)
        .map_or_default(|b| String::from_utf8_lossy(&b).into_owned());
    let recorded_count = lines
        .next()
        .and_then(crate::wasm_runtime::rpc_hex_decode)
        .and_then(|b| String::from_utf8_lossy(&b).parse::<usize>().ok())
        .unwrap_or(0);
    let orig_args: Vec<String> = lines
        .filter_map(crate::wasm_runtime::rpc_hex_decode)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect();
    if triple.is_empty() {
        return;
    }
    let mut cur_count = 0_usize;
    let mut has_newer_obj = false;
    for entry in std::fs::read_dir(cwd.join(".wasm_objs"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let p = entry.path();
        if p.extension().is_some_and(|ext| ext == "o") {
            cur_count += 1;
            if std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= wasm_mtime)
            {
                has_newer_obj = true;
            }
        }
    }
    if !has_newer_obj && cur_count == recorded_count {
        return;
    }
    let stems: Vec<String> = parse_driver_args(DriverFlavor::Cobc, &orig_args)
        .ok()
        .map_or_default(|inv| {
            inv.inputs
                .iter()
                .filter_map(|s| {
                    if s == "-" {
                        Some("a")
                    } else {
                        Path::new(s).file_stem().and_then(|st| st.to_str())
                    }
                })
                .map(str::to_ascii_lowercase)
                .collect()
        });
    let mut r_args = vec![format!("--target={triple}"), String::from("-fno-wasm-opt")];
    if !sysroot.is_empty() {
        r_args.push(format!("--wasm-sysroot={sysroot}"));
    }
    r_args.extend(orig_args.clone());
    r_args.extend(collect_sandbox_wasm_objs(cwd, &stems));
    r_args.push(String::from("-o"));
    r_args.push(String::from(wasm_s));
    let mut out_b = Vec::new();
    let mut err_b = Vec::new();
    let _ignored = execute_compiler_driver(
        DriverFlavor::Cobc,
        &r_args,
        env_vars,
        cwd,
        &mut out_b,
        &mut err_b,
    );
    let mut new_body = format!(
        "{}\n{}\n{}\n",
        crate::wasm_runtime::rpc_hex_encode(triple.as_bytes()),
        crate::wasm_runtime::rpc_hex_encode(sysroot.as_bytes()),
        crate::wasm_runtime::rpc_hex_encode(cur_count.to_string().as_bytes())
    );
    for arg in &orig_args {
        new_body.push_str(&crate::wasm_runtime::rpc_hex_encode(arg.as_bytes()));
        new_body.push('\n');
    }
    let _ignored = std::fs::write(&relink_path, new_body.as_bytes());
}

/// Handles `_coblang_bin/coblang-wasm-exec` (`--wasm-run-cmd <wasm_path> <argv0> [guest_args...]`),
/// lazily relinking `<wasm_path>` if newer `.wasm_objs/*.o` modules were compiled after `-x`.
///
/// # Arguments
///
/// * `args` - Full CLI vector starting with `"--wasm-run-cmd"`.
/// * `env_vars` - Explicit `(KEY, VALUE)` environment overrides.
/// * `cwd` - Sandbox working directory.
/// * `stderr` - Error stream for runtime launch failures.
pub(super) fn execute_wasm_shell_run_cmd(
    args: &[String],
    env_vars: &[(String, String)],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> u8 {
    let (Some(wasm_s), Some(argv0_s)) = (args.get(1), args.get(2)) else {
        return 1;
    };
    let wasm_path = PathBuf::from(wasm_s);
    let guest_args = args.get(3..).unwrap_or(&[]);
    maybe_relink_wasm_shell_executable(wasm_s, &wasm_path, env_vars, cwd);

    let eff_env: Vec<(String, String)> = if env_vars.is_empty() {
        std::env::vars().collect()
    } else {
        env_vars.to_vec()
    };
    let plan = WasmtimeInvocationPlan {
        wasm_path: &wasm_path,
        argv0: Some(argv0_s),
        guest_args,
        env_vars: &eff_env,
        cwd,
        invoke_export: None,
    };
    match execute_wasm_command_inherited(&plan) {
        Ok(code) => code,
        Err(err) => {
            let _ignored = write!(stderr, "libcob: error: {err}{LF}");
            1
        }
    }
}
