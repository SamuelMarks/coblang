//! WebAssembly guest runtime coverage runner and in-guest `.profraw` serializer.
//!
//! Executes across `wasm32-wasip1`, `wasm32-wasip2`, `wasm32-unknown-unknown`, and
//! `wasm64-unknown-unknown` under Wasmtime to verify 100.00% unit-test coverage of all WebAssembly
//! and WASI platform runtime code paths.
#![cfg_attr(
    target_family = "wasm",
    expect(
        unsafe_code,
        reason = "Exercises C-ABI runtime entrypoints, LLVM instrprof linker sections, and WASI vtable callbacks."
    )
)]

/// Satisfies LLVM `-C instrument-coverage` runtime symbol references when `-Z no-profiler-runtime` is active.
#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub static __llvm_profile_runtime: i32 = 0;

/// Freestanding WASI command entrypoint forwarding `_start` to `wasm_suite::run_entry` on `wasm*-unknown-unknown`.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[unsafe(no_mangle)]
pub extern "C" fn _start() {
    wasm_suite::run_entry();
}

/// Freestanding 128-bit fused-multiply-add stub satisfying `compiler_builtins` under `--no-gc-sections`.
///
/// # Arguments
///
/// * `_out` - Output buffer pointer address.
/// * `_a0` - First operand low 64-bit word.
/// * `_a1` - First operand high 64-bit word.
/// * `_b0` - Second operand low 64-bit word.
/// * `_b1` - Second operand high 64-bit word.
/// * `_c0` - Third operand low 64-bit word.
/// * `_c1` - Third operand high 64-bit word.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[unsafe(no_mangle)]
pub const extern "C" fn fmal(
    _out: usize,
    _a0: u64,
    _a1: u64,
    _b0: u64,
    _b1: u64,
    _c0: u64,
    _c1: u64,
) {
}

/// Freestanding 128-bit round-to-integral stub satisfying `compiler_builtins` under `--no-gc-sections`.
///
/// # Arguments
///
/// * `_out` - Output buffer pointer address.
/// * `_a0` - Operand low 64-bit word.
/// * `_a1` - Operand high 64-bit word.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[unsafe(no_mangle)]
pub const extern "C" fn rintl(_out: usize, _a0: u64, _a1: u64) {}

/// Single-threaded `pthread_detach` stub satisfying `libstd` under `--no-gc-sections` on `wasm32-wasip2`.
///
/// # Arguments
///
/// * `_thread` - Opaque synthetic `pthread_t` handle.
#[cfg(all(target_os = "wasi", target_env = "p2", not(target_feature = "atomics")))]
#[unsafe(no_mangle)]
pub const extern "C" fn pthread_detach(_thread: usize) -> i32 {
    0
}

/// Compatibility `__wasilibc_random` bridge delegating to `wasi-sdk` 25 `getentropy` under `--no-gc-sections` on `wasm32-wasip2`.
///
/// # Arguments
///
/// * `buf` - Destination byte buffer pointer.
/// * `buf_len` - Number of random bytes requested.
///
/// # Safety
///
/// `buf` must be valid for writes of `buf_len` bytes whenever `buf_len > 0`.
#[cfg(all(target_os = "wasi", target_env = "p2"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wasilibc_random(buf: *mut u8, buf_len: usize) -> i32 {
    unsafe extern "C" {
        /// `wasi-libc` entropy fill entrypoint (`<= 256` bytes per call).
        ///
        /// # Arguments
        ///
        /// * `buffer` - Output byte pointer.
        /// * `length` - Chunk byte length (`<= 256`).
        fn getentropy(buffer: *mut u8, length: usize) -> i32;
    }
    let mut offset = 0_usize;
    while offset < buf_len {
        let chunk = (buf_len - offset).min(256);
        // SAFETY: `offset + chunk <= buf_len`, and caller upholds write validity of `buf` for `buf_len` bytes.
        let rc = unsafe { getentropy(buf.add(offset), chunk) };
        if rc != 0 {
            return rc;
        }
        offset += chunk;
    }
    0
}

/// Guest `.profraw` serializer and WebAssembly runtime unit-test suite.
#[cfg(target_family = "wasm")]
pub mod wasm_suite;

/// Entrypoint for the WebAssembly guest runtime coverage runner example.
fn main() {
    #[cfg(not(target_family = "wasm"))]
    {
        for profile in [
            coblang_common::WasmFeatureProfile::Mvp,
            coblang_common::WasmFeatureProfile::ModernBaseline,
            coblang_common::WasmFeatureProfile::HighPerfSimdTailCall,
            coblang_common::WasmFeatureProfile::ThreadsSharedMem,
            coblang_common::WasmFeatureProfile::Memory64Simd,
        ] {
            let _fs = coblang_common::WasmFeatureSet::from_profile(profile);
        }
    }
    #[cfg(target_family = "wasm")]
    wasm_suite::run_entry();
}

/// Exercises `main()` during native `cargo llvm-cov --all-targets` runs.
#[cfg(not(target_family = "wasm"))]
#[test]
fn native_example_smoke() {
    main();
}
