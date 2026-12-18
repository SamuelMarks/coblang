//! Build script configuring target ELF `-rdynamic` symbol exports and Windows PE/COFF `8 MiB` test stack reserves.

#![forbid(unsafe_code)]

/// Shared pure-safe target linker directive planner.
#[path = "src/build_directives.rs"]
pub mod build_directives;

/// Emits target-specific linker directives for test binaries (`-rdynamic` on ELF, `/STACK:8388608` on MSVC).
fn main() {
    for directive in build_directives::collect_dynload_build_directives_from_env() {
        println!("{directive}");
    }
}
