//! Build script configuring ELF `-rdynamic` symbol exports and Windows PE/COFF `8 MiB` stack reserves.

/// Emits target-specific linker directives for runner and test targets (`-rdynamic` on ELF, `/STACK:8388608` and `/BREPRO` on MSVC).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        println!("cargo:rustc-link-arg-bins=-rdynamic");
        println!("cargo:rustc-link-arg-tests=-rdynamic");
    }
    #[cfg(target_env = "msvc")]
    {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        println!("cargo:rustc-link-arg-bins=/BREPRO");
        println!("cargo:rustc-link-arg-tests=/STACK:8388608");
    }
}
