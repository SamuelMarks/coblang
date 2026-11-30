//! Build script ensuring ELF targets export dynamic symbols for `dlopen(NULL)` and mark `libcoblang_rt.so` `NODELETE`.

/// Emits `-rdynamic` for test targets and `-Wl,-z,nodelete` for the `cdylib` runtime on non-Apple Unix platforms.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
        println!("cargo:rustc-link-arg-tests=-rdynamic");
    }
}
