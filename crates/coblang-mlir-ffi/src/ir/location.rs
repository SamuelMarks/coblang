//! Safe lifetime-branded MLIR `Location` handle.

use core::ffi::c_uint;
use std::marker::PhantomData;

use crate::context::Context;
use crate::mlir_c::{
    MlirLocation, MlirStringRef, mlirLocationFileLineColGet, mlirLocationUnknownGet,
};

/// Source location attached to an MLIR operation or block argument (`MlirLocation`).
#[derive(Debug, Clone, Copy)]
pub struct Location<'c> {
    /// Underlying C `MlirLocation`.
    raw: MlirLocation,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> Location<'c> {
    /// Creates a file/line/column [`Location`] interned in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `file` - Source file path string.
    /// * `line` - One-based line number.
    /// * `column` - One-based column number.
    #[must_use]
    pub fn new(context: &'c Context, file: &str, line: usize, column: usize) -> Self {
        let line_u32 = c_uint::try_from(line).unwrap_or(c_uint::MAX);
        let col_u32 = c_uint::try_from(column).unwrap_or(c_uint::MAX);
        #[expect(
            unsafe_code,
            reason = "Interns file/line/column `MlirLocation` in `MlirContext`."
        )]
        // SAFETY: `context.to_raw()` is live and `MlirStringRef::from_str(file)` outlives the call.
        let raw = unsafe {
            mlirLocationFileLineColGet(
                context.to_raw(),
                MlirStringRef::from_str(file),
                line_u32,
                col_u32,
            )
        };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Creates an `unknown` [`Location`] interned in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    #[must_use]
    pub fn unknown(context: &'c Context) -> Self {
        #[expect(
            unsafe_code,
            reason = "Interns unknown `MlirLocation` in `MlirContext`."
        )]
        // SAFETY: `context.to_raw()` is a live `MlirContext`.
        let raw = unsafe { mlirLocationUnknownGet(context.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Wraps a raw `MlirLocation` belonging to `'c`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Valid `MlirLocation`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid `MlirLocation` interned in `'c`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Wraps a valid `MlirLocation` handle belonging to `'c`."
    )]
    pub const unsafe fn from_raw(raw: MlirLocation) -> Self {
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Returns the raw `MlirLocation` handle.
    #[must_use]
    pub const fn to_raw(self) -> MlirLocation {
        self.raw
    }
}
