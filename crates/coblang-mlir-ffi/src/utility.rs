//! Dialect, pass, and LLVM IR translation registration helpers.

use std::sync::Once;

use crate::context::{Context, DialectRegistry};
use crate::mlir_c::{
    mlirRegisterAllDialects, mlirRegisterAllLLVMTranslations, mlirRegisterAllPasses,
};

/// Synchronizes global MLIR pass registry initialization across threads.
static REGISTER_PASSES_ONCE: Once = Once::new();

/// Registers all upstream MLIR dialects (`arith`, `cf`, `func`, `llvm`, `scf`, `memref`, etc.) into `registry`.
///
/// # Arguments
///
/// * `registry` - Target [`DialectRegistry`].
pub fn register_all_dialects(registry: &DialectRegistry) {
    #[expect(
        unsafe_code,
        reason = "Registers upstream MLIR dialects into `MlirDialectRegistry`."
    )]
    // SAFETY: `registry.to_raw()` is a valid owned `MlirDialectRegistry`.
    unsafe {
        mlirRegisterAllDialects(registry.to_raw());
    }
}

/// Registers all MLIR-to-LLVM-IR dialect translation interfaces on `context`.
///
/// # Arguments
///
/// * `context` - Target [`Context`].
pub fn register_all_llvm_translations(context: &Context) {
    #[expect(
        unsafe_code,
        reason = "Registers LLVM IR translation interfaces on `MlirContext`."
    )]
    // SAFETY: `context.to_raw()` is a valid owned `MlirContext`.
    unsafe {
        mlirRegisterAllLLVMTranslations(context.to_raw());
    }
}

/// Registers all upstream MLIR transformation and conversion passes exactly once per process.
pub fn register_all_passes() {
    REGISTER_PASSES_ONCE.call_once(|| {
        #[expect(
            unsafe_code,
            reason = "One-time global registration of upstream MLIR passes."
        )]
        // SAFETY: Guarded by `Once` because MLIR's global pass registry is non-reentrant.
        unsafe {
            mlirRegisterAllPasses();
        }
    });
}
