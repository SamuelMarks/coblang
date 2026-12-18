//! Build script ensuring target ELF binaries export dynamic symbols for `dlopen(NULL)` and mark `libcoblang_rt.so` `NODELETE`.

#![forbid(unsafe_code)]

/// Shared pure-safe target linker and `cfg(coverage)` directive planner.
#[path = "src/build_directives.rs"]
pub mod build_directives;

/// Emits `-rdynamic` for test targets and `-Wl,-z,nodelete` for the `cdylib` runtime when targeting non-Apple Unix platforms.
fn main() {
    for directive in build_directives::collect_rt_abi_build_directives_from_env() {
        println!("{directive}");
    }
}
