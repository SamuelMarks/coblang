//! Unified parallel test runner, diagnostic matcher, and expectation ratchet for `coblang`.

use std::process::ExitCode;

/// Pure-safe target linker directive planner for `tools/test-runner/build.rs`.
pub mod build_directives;
/// Host environment capability probing for conditional `SKIP` gating.
pub mod capabilities;
/// Command-line argument parsing and subcommand dispatch for `coblang-test`.
pub mod cli;
/// Parallel `.bundle` test execution engine and CCVS-85/Autotest evaluators.
pub mod engine;
/// Compiler diagnostic parser and line/severity expectation matcher.
pub mod matcher;
/// Sandboxed child-process execution, timeout enforcement, and PTY wrapping.
pub mod process;
/// Monotonic `baseline.toml` expectation loader, comparator, and `SCOREBOARD` emitter.
pub mod ratchet;
/// Clean-room shell-step interpreter for multi-command Autotest bundles.
pub mod shell_driver;

/// Compile-time [`coblang_common::TargetOsFamily`] of the active test runner host.
#[cfg(windows)]
pub(crate) const HOST_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::Windows;
/// Compile-time [`coblang_common::TargetOsFamily`] of the active test runner host.
#[cfg(target_os = "macos")]
pub(crate) const HOST_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::MacOs;
/// Compile-time [`coblang_common::TargetOsFamily`] of the active test runner host.
#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) const HOST_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::Linux;

/// Validates that the test runner crate links cleanly with [`coblang_scaffold_driver`].
///
/// # Errors
///
/// Never returns an error; returns the deterministic scaffold exit status (`78`).
pub const fn runner_smoke_check() -> coblang_common::Result<u8> {
    Ok(coblang_scaffold_driver::scaffold_unimplemented_exit_code())
}

/// Process entry point invoked by the `coblang-test` binary.
pub fn cli_main_env() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let env_vars: Vec<(String, String)> = std::env::vars().collect();
    let dot = std::path::PathBuf::from(".");
    let cwd = std::env::current_dir().unwrap_or(dot);
    if let Some(shim_code) =
        cli::try_run_embedded_shim(&args, &cwd, &env_vars, &mut stdin, &mut stdout, &mut stderr)
    {
        return ExitCode::from(shim_code);
    }
    let sandbox_root = std::env::temp_dir().join("coblang-runner-sandboxes");
    let code = cli::run_cli(&args, &sandbox_root, &mut stdout, &mut stderr);
    ExitCode::from(code)
}
