//! Build script configuring target ELF `-rdynamic` symbol exports and Windows PE/COFF `8 MiB` stack reserves.

#![forbid(unsafe_code)]

/// Shared pure-safe target linker directive planner.
#[path = "src/build_directives.rs"]
pub mod build_directives;

/// Emits target-specific linker directives for runner and test targets (`-rdynamic` on ELF, `/STACK:8388608` and `/BREPRO` on MSVC).
fn main() {
    for directive in build_directives::collect_runner_build_directives_from_env() {
        println!("{directive}");
    }
}
