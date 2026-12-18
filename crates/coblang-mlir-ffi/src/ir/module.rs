//! Safe lifetime-branded MLIR `Module` handle.

use std::ffi::CString;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;

use crate::context::Context;
use crate::ir::block::BlockRef;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationRef, OperationRefMut};
use crate::mlir_c::{
    MlirModule, MlirStringRef, mlirModuleCreateEmpty, mlirModuleCreateParse, mlirModuleDestroy,
    mlirModuleFromOperation, mlirModuleGetBody, mlirModuleGetOperation,
};

/// Owned top-level MLIR `builtin.module` (`MlirModule`).
#[derive(Debug)]
pub struct Module<'c> {
    /// Underlying C `MlirModule`.
    raw: MlirModule,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> Module<'c> {
    /// Creates an empty `builtin.module` at `location`.
    ///
    /// # Arguments
    ///
    /// * `location` - Module source [`Location`].
    #[must_use]
    pub fn new(location: Location<'c>) -> Self {
        #[expect(unsafe_code, reason = "Creates empty `MlirModule`.")]
        // SAFETY: `location.to_raw()` is a valid `MlirLocation` in `'c`.
        let raw = unsafe { mlirModuleCreateEmpty(location.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Parses textual MLIR `module` source in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `source` - Textual MLIR module text.
    #[must_use]
    pub fn parse(context: &'c Context, source: &str) -> Option<Self> {
        let nul_terminated = CString::new(source).ok()?;
        let sref = MlirStringRef {
            data: nul_terminated.as_ptr(),
            length: nul_terminated.as_bytes().len(),
        };
        #[expect(
            unsafe_code,
            reason = "Parses `MlirModule` via `mlirModuleCreateParse`."
        )]
        // SAFETY: `context.to_raw()` is live and `nul_terminated` outlives `mlirModuleCreateParse`.
        let raw = unsafe { mlirModuleCreateParse(context.to_raw(), sref) };
        if raw.ptr.is_null() {
            None
        } else {
            Some(Self {
                raw,
                _context: PhantomData,
            })
        }
    }

    /// Converts an owned [`Operation`] into a [`Module`] if it is a `builtin.module`, or returns `Err(operation)`.
    ///
    /// # Arguments
    ///
    /// * `operation` - Candidate `builtin.module` [`Operation`].
    ///
    /// # Errors
    ///
    /// Returns `Err(operation)` unchanged if `operation` is not a `builtin.module`.
    pub fn from_operation(operation: Operation<'c>) -> Result<Self, Operation<'c>> {
        #[expect(
            unsafe_code,
            reason = "Checks and converts `MlirOperation` via `mlirModuleFromOperation`."
        )]
        // SAFETY: `operation.to_raw()` is a valid `MlirOperation`.
        let raw =
            unsafe { mlirModuleFromOperation(super::operation::OperationLike::to_raw(&operation)) };
        if raw.ptr.is_null() {
            Err(operation)
        } else {
            let _consumed = ManuallyDrop::new(operation);
            Ok(Self {
                raw,
                _context: PhantomData,
            })
        }
    }

    /// Returns the single top-level body [`BlockRef`] of `self`.
    #[must_use]
    pub fn body<'a>(&'a self) -> BlockRef<'c, 'a> {
        #[expect(unsafe_code, reason = "Borrows body `MlirBlock` of `MlirModule`.")]
        // SAFETY: Every `MlirModule` owns a non-null single-block body region live for `'a`.
        unsafe {
            BlockRef::from_raw(mlirModuleGetBody(self.raw))
        }
    }

    /// Views `self` as its underlying `builtin.module` [`OperationRef`].
    #[must_use]
    pub fn as_operation<'a>(&'a self) -> OperationRef<'c, 'a> {
        #[expect(unsafe_code, reason = "Borrows root `MlirOperation` of `MlirModule`.")]
        // SAFETY: `mlirModuleGetOperation` borrows the non-null root operation of `self.raw`.
        unsafe {
            OperationRef::from_raw(mlirModuleGetOperation(self.raw))
        }
    }

    /// Mutably views `self` as its underlying `builtin.module` [`OperationRefMut`].
    #[must_use]
    pub fn as_operation_mut<'a>(&'a mut self) -> OperationRefMut<'c, 'a> {
        #[expect(
            unsafe_code,
            reason = "Mutably borrows root `MlirOperation` of `MlirModule`."
        )]
        // SAFETY: `self` is uniquely borrowed for `'a`.
        unsafe {
            OperationRefMut::from_raw(mlirModuleGetOperation(self.raw))
        }
    }
}

impl Drop for Module<'_> {
    /// Releases the underlying `MlirModule`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Disposes owned `MlirModule` in `Drop`.")]
        // SAFETY: `self.raw` is uniquely owned by `self`.
        unsafe {
            mlirModuleDestroy(self.raw);
        }
    }
}
