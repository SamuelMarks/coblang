//! Safe RAII `Context`, `DialectRegistry`, and active toolchain version query.

use coblang_common::LlvmToolchainVersion;

use crate::mlir_c::{
    MlirContext, MlirDialectRegistry, coblang_llvm_compiled_major_version,
    mlirContextAppendDialectRegistry, mlirContextCreate, mlirContextDestroy,
    mlirContextEnableMultithreading, mlirContextLoadAllAvailableDialects,
    mlirContextSetAllowUnregisteredDialects, mlirDialectRegistryCreate, mlirDialectRegistryDestroy,
};

/// Maps a compiled `LLVM_VERSION_MAJOR` integer (`20` or `23`) into [`LlvmToolchainVersion`].
///
/// # Arguments
///
/// * `major` - Compiled `LLVM_VERSION_MAJOR` value from `llvm_mlir_shim.c`.
#[must_use]
pub const fn map_compiled_major_version(major: u32) -> LlvmToolchainVersion {
    if major == 23 {
        LlvmToolchainVersion::V23
    } else {
        LlvmToolchainVersion::V20
    }
}

/// Returns the active LLVM and MLIR major toolchain version linked into this build (`20` or `23`).
#[must_use]
pub fn active_llvm_toolchain_version() -> LlvmToolchainVersion {
    #[expect(
        unsafe_code,
        reason = "Queries `LLVM_VERSION_MAJOR` compiled into `llvm_mlir_shim.c`."
    )]
    // SAFETY: `coblang_llvm_compiled_major_version` is a pure constant accessor in `llvm_mlir_shim.c`.
    let major = unsafe { coblang_llvm_compiled_major_version() };
    map_compiled_major_version(major)
}

/// Owned MLIR `DialectRegistry` populated prior to `Context` initialization.
#[derive(Debug)]
pub struct DialectRegistry {
    /// Underlying C `MlirDialectRegistry` handle.
    raw: MlirDialectRegistry,
}

impl DialectRegistry {
    /// Allocates an empty [`DialectRegistry`].
    #[must_use]
    pub fn new() -> Self {
        #[expect(
            unsafe_code,
            reason = "Calls `mlirDialectRegistryCreate` to allocate an owned registry."
        )]
        // SAFETY: `mlirDialectRegistryCreate` allocates a fresh owned registry with no preconditions.
        let raw = unsafe { mlirDialectRegistryCreate() };
        Self { raw }
    }

    /// Returns the raw `MlirDialectRegistry` handle.
    #[must_use]
    pub const fn to_raw(&self) -> MlirDialectRegistry {
        self.raw
    }
}

impl Default for DialectRegistry {
    /// Creates an empty [`DialectRegistry`].
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DialectRegistry {
    /// Releases the underlying `MlirDialectRegistry`.
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "Disposes owned `MlirDialectRegistry` in `Drop`."
        )]
        // SAFETY: `self.raw` is uniquely owned by `self` and destroyed once on drop.
        unsafe {
            mlirDialectRegistryDestroy(self.raw);
        }
    }
}

/// Owned MLIR `MLIRContext` governing interned types, attributes, identifiers, and dialects.
#[derive(Debug)]
pub struct Context {
    /// Underlying C `MlirContext` handle.
    raw: MlirContext,
}

impl Context {
    /// Allocates a fresh MLIR [`Context`].
    #[must_use]
    pub fn new() -> Self {
        #[expect(
            unsafe_code,
            reason = "Calls `mlirContextCreate` to allocate an owned context."
        )]
        // SAFETY: `mlirContextCreate` allocates an isolated owned `MlirContext`.
        let raw = unsafe { mlirContextCreate() };
        Self { raw }
    }

    /// Appends all dialects registered in `registry` to `self`.
    ///
    /// # Arguments
    ///
    /// * `registry` - Populated [`DialectRegistry`].
    pub fn append_dialect_registry(&self, registry: &DialectRegistry) {
        #[expect(
            unsafe_code,
            reason = "Appends `MlirDialectRegistry` into `MlirContext`."
        )]
        // SAFETY: Both `self.raw` and `registry.to_raw()` are live, valid handles.
        unsafe {
            mlirContextAppendDialectRegistry(self.raw, registry.to_raw());
        }
    }

    /// Eagerly loads every dialect appended to `self`.
    pub fn load_all_available_dialects(&self) {
        #[expect(unsafe_code, reason = "Loads registered dialects on `MlirContext`.")]
        // SAFETY: `self.raw` is a live `MlirContext`.
        unsafe {
            mlirContextLoadAllAvailableDialects(self.raw);
        }
    }

    /// Configures whether operations from unregistered dialects (such as `cobol.*`) are permitted.
    ///
    /// # Arguments
    ///
    /// * `allowed` - `true` to allow unregistered dialect operations.
    pub fn set_allow_unregistered_dialects(&self, allowed: bool) {
        #[expect(
            unsafe_code,
            reason = "Configures `allowUnregisteredDialects` on `MlirContext`."
        )]
        // SAFETY: `self.raw` is a live `MlirContext`.
        unsafe {
            mlirContextSetAllowUnregisteredDialects(self.raw, allowed);
        }
    }

    /// Enables or disables internal MLIR pass-manager multi-threading on `self`.
    ///
    /// # Arguments
    ///
    /// * `enabled` - `true` to enable MLIR thread pool execution.
    pub fn enable_multi_threading(&self, enabled: bool) {
        #[expect(unsafe_code, reason = "Configures multi-threading on `MlirContext`.")]
        // SAFETY: `self.raw` is a live `MlirContext`.
        unsafe {
            mlirContextEnableMultithreading(self.raw, enabled);
        }
    }

    /// Returns the raw `MlirContext` handle.
    #[must_use]
    pub const fn to_raw(&self) -> MlirContext {
        self.raw
    }
}

impl Default for Context {
    /// Creates a fresh [`Context`].
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Context {
    /// Releases the underlying `MlirContext`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Disposes owned `MlirContext` in `Drop`.")]
        // SAFETY: `self.raw` is uniquely owned by `self` and outlives all `'c`-branded IR handles.
        unsafe {
            mlirContextDestroy(self.raw);
        }
    }
}
