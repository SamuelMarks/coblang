//! Dialect, pass, and LLVM IR translation registration helpers.

use std::sync::Once;

use crate::context::{Context, DialectRegistry};
use crate::mlir_c::{
    coblang_mlir_register_dialects, coblang_mlir_register_llvm_translations,
    coblang_mlir_register_passes,
};

/// Synchronizes global MLIR pass registry initialization across threads.
static REGISTER_PASSES_ONCE: Once = Once::new();

/// Registers all MLIR dialects (`arith`, `cf`, `dlti`, `func`, `index`, `llvm`, `memref`, `scf`, `ub`)
/// and LLVM conversion extensions required by `coblang` into `registry`.
///
/// # Arguments
///
/// * `registry` - Target [`DialectRegistry`].
pub fn register_all_dialects(registry: &DialectRegistry) {
    #[expect(
        unsafe_code,
        reason = "Registers required MLIR dialects and conversion extensions into `MlirDialectRegistry`."
    )]
    // SAFETY: `registry.to_raw()` is a valid owned `MlirDialectRegistry`.
    unsafe {
        coblang_mlir_register_dialects(registry.to_raw());
    }
}

/// Registers `builtin` and `llvm` MLIR-to-LLVM-IR dialect translation interfaces on `context`.
///
/// # Arguments
///
/// * `context` - Target [`Context`].
pub fn register_all_llvm_translations(context: &Context) {
    #[expect(
        unsafe_code,
        reason = "Registers `builtin` and `llvm` LLVM IR translation interfaces on `MlirContext`."
    )]
    // SAFETY: `context.to_raw()` is a valid owned `MlirContext`.
    unsafe {
        coblang_mlir_register_llvm_translations(context.to_raw());
    }
}

/// Initializes the MLIR pass subsystem once per process.
pub fn register_all_passes() {
    REGISTER_PASSES_ONCE.call_once(|| {
        #[expect(unsafe_code, reason = "One-time initialization of the MLIR pass shim.")]
        // SAFETY: Guarded by `Once` for thread-safe idempotent initialization.
        unsafe {
            coblang_mlir_register_passes();
        }
    });
}
