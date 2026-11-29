//! Build script ensuring runner and test binaries on ELF targets export dynamic symbols for `dlopen(NULL)`.

/// Emits `-rdynamic` for binary and test targets on non-Apple Unix platforms so `InProcessCompiler` symbol lookup succeeds identically to macOS.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        println!("cargo:rustc-link-arg-bins=-rdynamic");
        println!("cargo:rustc-link-arg-tests=-rdynamic");
    }
}
