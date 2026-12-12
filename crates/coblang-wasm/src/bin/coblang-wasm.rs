//! Entry point for the `coblang-wasm` CLI binary (native and self-hosted `wasm32-wasip1`).

#![forbid(unsafe_code)]

use std::process::ExitCode;

/// Runs the `coblang-wasm` self-hosted frontend & WebAssembly inspection CLI.
fn main() -> ExitCode {
    coblang_wasm::main_entry()
}
