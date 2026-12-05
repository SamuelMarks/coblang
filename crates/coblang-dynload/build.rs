//! Build script configuring ELF `-rdynamic` symbol exports and Windows PE/COFF `8 MiB` test stack reserves.

/// Emits target-specific linker directives for test binaries (`-rdynamic` on ELF, `/STACK:8388608` on MSVC).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        println!("cargo:rustc-link-arg-tests=-rdynamic");
    }
    #[cfg(target_env = "msvc")]
    {
        println!("cargo:rustc-link-arg-tests=/STACK:8388608");
    }
}
