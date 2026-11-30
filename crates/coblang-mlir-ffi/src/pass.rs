//! Safe RAII `Pass`, `PassManager`, `OpPassManager`, and MLIR 20/23 pass constructors.

use std::marker::PhantomData;

use coblang_common::{CoblangError, Result};

use crate::context::Context;
use crate::ir::Module;
use crate::mlir_c::{
    MlirOpPassManager, MlirPass, MlirPassManager, MlirStringRef, mlirOpPassManagerAddOwnedPass,
    mlirPassManagerAddOwnedPass, mlirPassManagerCreate, mlirPassManagerDestroy,
    mlirPassManagerEnableVerifier, mlirPassManagerGetNestedUnder, mlirPassManagerRunOnOp,
};

/// Owned MLIR pass instance transferred into a [`PassManager`] or [`OpPassManager`].
#[derive(Debug)]
pub struct Pass {
    /// Underlying C `MlirPass` handle.
    raw: MlirPass,
}

impl Pass {
    /// Wraps a freshly constructed `MlirPass`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Newly allocated `MlirPass` handle.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid unattached `MlirPass` returned by an MLIR pass constructor.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Wraps an owned `MlirPass` handle from `llvm_mlir_shim.c`."
    )]
    pub const unsafe fn from_raw(raw: MlirPass) -> Self {
        Self { raw }
    }

    /// Consumes `self` and transfers ownership of the raw `MlirPass` to MLIR.
    #[must_use]
    pub const fn into_raw(self) -> MlirPass {
        self.raw
    }
}

/// Nested operation-scoped pass manager (`OpPassManager`, e.g. `func.func`).
#[derive(Debug, Clone, Copy)]
pub struct OpPassManager<'c, 'a> {
    /// Underlying borrowed `MlirOpPassManager`.
    raw: MlirOpPassManager,
    /// Ties `self` to its parent [`PassManager`] and [`Context`].
    _marker: PhantomData<&'a PassManager<'c>>,
}

impl OpPassManager<'_, '_> {
    /// Appends `pass` to this nested [`OpPassManager`].
    ///
    /// # Arguments
    ///
    /// * `pass` - Owned [`Pass`] transferred into MLIR.
    pub fn add_pass(&self, pass: Pass) {
        #[expect(
            unsafe_code,
            reason = "Transfers owned `MlirPass` into nested `MlirOpPassManager`."
        )]
        // SAFETY: `self.raw` is borrowed from a live `PassManager` and `pass.into_raw()` transfers ownership.
        unsafe {
            mlirOpPassManagerAddOwnedPass(self.raw, pass.into_raw());
        }
    }
}

/// Top-level MLIR [`PassManager`] bound to a [`Context`].
#[derive(Debug)]
pub struct PassManager<'c> {
    /// Underlying owned `MlirPassManager`.
    raw: MlirPassManager,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> PassManager<'c> {
    /// Creates a new [`PassManager`] bound to `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    #[must_use]
    pub fn new(context: &'c Context) -> Self {
        #[expect(
            unsafe_code,
            reason = "Allocates an owned `MlirPassManager` on `MlirContext`."
        )]
        // SAFETY: `context.to_raw()` is a live `MlirContext`.
        let raw = unsafe { mlirPassManagerCreate(context.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Enables or disables MLIR's verifier between passes.
    ///
    /// # Arguments
    ///
    /// * `enabled` - `true` to verify IR invariants after each pass.
    pub fn enable_verifier(&self, enabled: bool) {
        #[expect(unsafe_code, reason = "Configures verifier flag on `MlirPassManager`.")]
        // SAFETY: `self.raw` is a live `MlirPassManager`.
        unsafe {
            mlirPassManagerEnableVerifier(self.raw, enabled);
        }
    }

    /// Appends `pass` to the top-level module pipeline.
    ///
    /// # Arguments
    ///
    /// * `pass` - Owned [`Pass`] transferred into `self`.
    pub fn add_pass(&self, pass: Pass) {
        #[expect(
            unsafe_code,
            reason = "Transfers owned `MlirPass` into `MlirPassManager`."
        )]
        // SAFETY: `self.raw` is a live `MlirPassManager` and `pass.into_raw()` transfers ownership.
        unsafe {
            mlirPassManagerAddOwnedPass(self.raw, pass.into_raw());
        }
    }

    /// Returns a nested [`OpPassManager`] targeting child operations named `name` (e.g. `"func.func"`).
    ///
    /// # Arguments
    ///
    /// * `name` - Dialect-qualified operation name.
    #[must_use]
    pub fn nested_under<'a>(&'a self, name: &str) -> OpPassManager<'c, 'a> {
        #[expect(
            unsafe_code,
            reason = "Borrows nested `MlirOpPassManager` from `MlirPassManager`."
        )]
        // SAFETY: `self.raw` outlives `'a` and `MlirStringRef::from_str(name)` is valid during the call.
        let raw = unsafe { mlirPassManagerGetNestedUnder(self.raw, MlirStringRef::from_str(name)) };
        OpPassManager {
            raw,
            _marker: PhantomData,
        }
    }

    /// Runs all configured passes in `self` over `module`.
    ///
    /// # Arguments
    ///
    /// * `module` - Mutable [`Module`] transformed in place.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirPassExecution`] if any pass signals failure.
    pub fn run(&self, module: &mut Module<'c>) -> Result<()> {
        #[expect(
            unsafe_code,
            reason = "Executes `MlirPassManager` on `MlirModule` operation."
        )]
        // SAFETY: Both `self.raw` and `module.as_operation().to_raw()` belong to `'c`.
        let status = unsafe { mlirPassManagerRunOnOp(self.raw, module.as_operation().to_raw()) };
        if status.is_success() {
            Ok(())
        } else {
            Err(CoblangError::MlirPassExecution {
                pass_pipeline: String::from("PassManager::run"),
                message: String::from("MLIR pass pipeline returned failure LogicalResult"),
            })
        }
    }
}

impl Drop for PassManager<'_> {
    /// Releases the underlying `MlirPassManager`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Disposes owned `MlirPassManager` in `Drop`.")]
        // SAFETY: `self.raw` is uniquely owned by `self`.
        unsafe {
            mlirPassManagerDestroy(self.raw);
        }
    }
}

/// General MLIR transformation passes normalized across MLIR 20 and MLIR 23.
pub mod transform {
    use super::Pass;
    use crate::mlir_c::{
        coblang_mlir_create_canonicalizer_pass, coblang_mlir_create_cse_pass,
        coblang_mlir_create_sccp_pass,
    };

    /// Creates the MLIR canonicalizer pass.
    #[must_use]
    pub fn create_canonicalizer() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs canonicalizer `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_canonicalizer_pass())
        }
    }

    /// Creates the MLIR common-subexpression elimination (`CSE`) pass.
    #[must_use]
    pub fn create_cse() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs CSE `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_cse_pass())
        }
    }

    /// Creates the MLIR sparse conditional constant propagation (`SCCP`) pass.
    #[must_use]
    pub fn create_sccp() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs SCCP `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_sccp_pass())
        }
    }
}

/// Dialect-to-LLVM conversion passes normalized across MLIR 20 and MLIR 23.
pub mod conversion {
    use super::Pass;
    use crate::mlir_c::{
        coblang_mlir_create_arith_to_llvm_pass, coblang_mlir_create_control_flow_to_llvm_pass,
        coblang_mlir_create_finalize_memref_to_llvm_pass, coblang_mlir_create_func_to_llvm_pass,
        coblang_mlir_create_reconcile_unrealized_casts_pass,
        coblang_mlir_create_scf_to_control_flow_pass,
    };

    /// Creates the `scf`-to-`cf` conversion pass.
    #[must_use]
    pub fn create_scf_to_control_flow() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs `scf-to-cf` `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_scf_to_control_flow_pass())
        }
    }

    /// Creates the `arith`-to-`llvm` conversion pass.
    #[must_use]
    pub fn create_arith_to_llvm() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs `arith-to-llvm` `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_arith_to_llvm_pass())
        }
    }

    /// Creates the `cf`-to-`llvm` conversion pass.
    #[must_use]
    pub fn create_control_flow_to_llvm() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs `cf-to-llvm` `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_control_flow_to_llvm_pass())
        }
    }

    /// Creates the `func`-to-`llvm` conversion pass.
    #[must_use]
    pub fn create_func_to_llvm() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs `func-to-llvm` `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_func_to_llvm_pass())
        }
    }

    /// Creates the `finalize-memref-to-llvm` conversion pass.
    #[must_use]
    pub fn create_finalize_mem_ref_to_llvm() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs `finalize-memref-to-llvm` `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_finalize_memref_to_llvm_pass())
        }
    }

    /// Creates the `reconcile-unrealized-casts` conversion pass.
    #[must_use]
    pub fn create_reconcile_unrealized_casts() -> Pass {
        #[expect(
            unsafe_code,
            reason = "Constructs `reconcile-unrealized-casts` `MlirPass` via `llvm_mlir_shim.c`."
        )]
        // SAFETY: Returns a freshly allocated `MlirPass`.
        unsafe {
            Pass::from_raw(coblang_mlir_create_reconcile_unrealized_casts_pass())
        }
    }
}
