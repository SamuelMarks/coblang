//! Build script adding Homebrew library search paths (`zstd` / `zlib`) on macOS when linking MLIR 20 or 23.

#![forbid(unsafe_code)]

/// Shared pure-safe Homebrew native search-path directive planner.
#[path = "src/build_directives.rs"]
pub mod build_directives;

/// Emits native link search directories for Homebrew system dependencies required by MLIR 20 and MLIR 23.
fn main() {
    for directive in build_directives::collect_mlir_build_directives_from_env() {
        println!("{directive}");
    }
}
