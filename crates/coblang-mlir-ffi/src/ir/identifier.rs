//! Safe lifetime-branded MLIR `Identifier` handle.

use std::marker::PhantomData;

use crate::context::Context;
use crate::mlir_c::{
    MlirIdentifier, MlirStringRef, mlirIdentifierEqual, mlirIdentifierGet, mlirIdentifierStr,
};
use crate::string_ref::StringRef;

/// Interned MLIR operation/attribute identifier (`MlirIdentifier`).
#[derive(Debug, Clone, Copy)]
pub struct Identifier<'c> {
    /// Underlying C `MlirIdentifier`.
    raw: MlirIdentifier,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> Identifier<'c> {
    /// Interns `value` in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `value` - Identifier name slice.
    #[must_use]
    pub fn new(context: &'c Context, value: &str) -> Self {
        #[expect(unsafe_code, reason = "Interns `MlirIdentifier` in `MlirContext`.")]
        // SAFETY: `context.to_raw()` is live and `MlirStringRef::from_str(value)` outlives the call.
        let raw = unsafe { mlirIdentifierGet(context.to_raw(), MlirStringRef::from_str(value)) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Wraps a raw `MlirIdentifier` belonging to `'c`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Valid `MlirIdentifier`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid `MlirIdentifier` interned in `'c`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Wraps a valid `MlirIdentifier` interned in `'c`."
    )]
    pub const unsafe fn from_raw(raw: MlirIdentifier) -> Self {
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Returns the interned [`StringRef`] backing `self`.
    #[must_use]
    pub fn as_string_ref(&self) -> StringRef<'c> {
        #[expect(
            unsafe_code,
            reason = "Reads context-interned `MlirStringRef` from `MlirIdentifier`."
        )]
        // SAFETY: `self.raw` is interned in `'c`, so the returned `MlirStringRef` lives for `'c`.
        unsafe {
            StringRef::from_raw(mlirIdentifierStr(self.raw))
        }
    }

    /// Returns the raw `MlirIdentifier` handle.
    #[must_use]
    pub const fn to_raw(self) -> MlirIdentifier {
        self.raw
    }
}

impl PartialEq for Identifier<'_> {
    /// Compares `self` and `other` by interned `MlirIdentifier` identity.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`Identifier`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(
            unsafe_code,
            reason = "Compares two `MlirIdentifier` handles via `mlirIdentifierEqual`."
        )]
        // SAFETY: Both `MlirIdentifier` handles are valid pointers.
        unsafe {
            mlirIdentifierEqual(self.raw, other.raw)
        }
    }
}

impl Eq for Identifier<'_> {}
