//! Build script adding native library search paths (`zstd` / `zlib`) on macOS Homebrew and Windows vcpkg/LLVM prefixes.

#![forbid(unsafe_code)]

/// Shared pure-safe native search-path directive planner.
#[path = "src/build_directives.rs"]
pub mod build_directives;

/// Emits native link search directories for system dependencies (`zstd`, `zlib`, `DIA SDK`) required by LLVM/MLIR 20 and 23.
fn main() {
    for directive in build_directives::collect_codegen_build_directives_from_env() {
        println!("{directive}");
    }
}
