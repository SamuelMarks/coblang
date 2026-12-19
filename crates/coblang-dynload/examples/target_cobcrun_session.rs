//! Cross-ISA target `cobcrun` dynamic module execution helper binary.
//!
//! Built for the guest target triple (`--target <TRIPLE>`) without LLVM/MLIR dependencies so the
//! host `cobcrun` driver can delegate native `.so`/`.dylib` `dlopen` sessions across architectures.

use std::process::ExitCode;

/// Dispatches count-delimited CLI arguments to [`coblang_dynload::run_target_cobcrun_session_cli`].
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut err = std::io::stderr();
    ExitCode::from(coblang_dynload::run_target_cobcrun_session_cli(
        &args, &mut err,
    ))
}

/// Smoke tests for the cross-ISA `target_cobcrun_session` example entrypoint.
#[cfg(test)]
mod tests {
    /// Verifies malformed CLI handling and exercises `main()` during `cargo llvm-cov --all-targets`.
    #[test]
    fn empty_args_returns_error_exit_code() {
        let mut err = Vec::new();
        assert_eq!(
            coblang_dynload::run_target_cobcrun_session_cli(&[], &mut err),
            1
        );
        let _exit_code = super::main();
    }
}
