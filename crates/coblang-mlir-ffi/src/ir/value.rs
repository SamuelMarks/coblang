//! Safe lifetime-branded MLIR `Value` and `ValueLike` trait.

use std::marker::PhantomData;

use crate::context::Context;
use crate::ir::r#type::Type;
use crate::mlir_c::{MlirValue, mlirValueEqual, mlirValueGetType};

/// Trait shared by SSA value handles (`Value`, `BlockArgument`, `OperationResult`).
pub trait ValueLike<'c> {
    /// Returns the raw `MlirValue` handle.
    #[must_use]
    fn to_raw(&self) -> MlirValue;

    /// Returns the MLIR [`Type`] of this SSA value.
    #[must_use]
    fn r#type(&self) -> Type<'c> {
        #[expect(unsafe_code, reason = "Reads `MlirType` of `MlirValue`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirValue` belonging to `'c`.
        unsafe {
            Type::from_raw(mlirValueGetType(self.to_raw()))
        }
    }
}

/// Borrowed SSA value (`MlirValue`) tied to context `'c` and parent block/operation `'a`.
#[derive(Debug, Clone, Copy)]
pub struct Value<'c, 'a> {
    /// Underlying C `MlirValue`.
    raw: MlirValue,
    /// Ties `self` to `'c` and `'a`.
    _marker: PhantomData<(&'c Context, &'a ())>,
}

impl Value<'_, '_> {
    /// Wraps a raw `MlirValue` valid for `'c` and `'a`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirValue`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirValue` belonging to `'c` and live for `'a`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps a valid `MlirValue` handle.")]
    pub const unsafe fn from_raw(raw: MlirValue) -> Self {
        Self {
            raw,
            _marker: PhantomData,
        }
    }
}

impl<'c> ValueLike<'c> for Value<'c, '_> {
    /// Returns the raw `MlirValue` handle.
    fn to_raw(&self) -> MlirValue {
        self.raw
    }
}

impl PartialEq for Value<'_, '_> {
    /// Compares `self` and `other` via `mlirValueEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`Value`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two `MlirValue` handles.")]
        // SAFETY: Both `MlirValue` handles are valid pointers.
        unsafe {
            mlirValueEqual(self.raw, other.raw)
        }
    }
}

impl Eq for Value<'_, '_> {}
