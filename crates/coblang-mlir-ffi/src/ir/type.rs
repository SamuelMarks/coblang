//! Safe lifetime-branded MLIR `Type`, `IntegerType`, `FunctionType`, and `RankedTensorType` handles.

use core::ffi::{c_uint, c_void};
use std::ffi::CString;
use std::fmt::{self, Display, Formatter};
use std::marker::PhantomData;
use std::ptr;

use crate::context::Context;
use crate::ir::attribute::Attribute;
use crate::mlir_c::{
    MlirAttribute, MlirStringRef, MlirType, mlirF32TypeGet, mlirF64TypeGet, mlirFunctionTypeGet,
    mlirIndexTypeGet, mlirIntegerTypeGet, mlirRankedTensorTypeGet, mlirTypeEqual, mlirTypeParseGet,
    mlirTypePrint,
};
use crate::string_ref::collect_string_callback;

/// Interned MLIR IR type (`MlirType`).
#[derive(Debug, Clone, Copy)]
pub struct Type<'c> {
    /// Underlying C `MlirType`.
    raw: MlirType,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> Type<'c> {
    /// Wraps a valid `MlirType` interned in `'c`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirType`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirType` interned in `'c`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps a valid `MlirType` interned in `'c`.")]
    pub const unsafe fn from_raw(raw: MlirType) -> Self {
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Parses textual MLIR type syntax (e.g. `"!llvm.struct<(ptr, i64)>"`) in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `source` - Textual MLIR type syntax.
    #[must_use]
    pub fn parse(context: &'c Context, source: &str) -> Option<Self> {
        let nul_terminated = CString::new(source).ok()?;
        let sref = MlirStringRef {
            data: nul_terminated.as_ptr(),
            length: nul_terminated.as_bytes().len(),
        };
        #[expect(unsafe_code, reason = "Parses `MlirType` via `mlirTypeParseGet`.")]
        // SAFETY: `context.to_raw()` is live and `nul_terminated` outlives `mlirTypeParseGet`.
        let raw = unsafe { mlirTypeParseGet(context.to_raw(), sref) };
        if raw.ptr.is_null() {
            None
        } else {
            Some(Self {
                raw,
                _context: PhantomData,
            })
        }
    }

    /// Returns the IEEE-754 `f32` [`Type`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    #[must_use]
    pub fn float32(context: &'c Context) -> Self {
        #[expect(unsafe_code, reason = "Fetches `f32` `MlirType`.")]
        // SAFETY: `context.to_raw()` is live.
        let raw = unsafe { mlirF32TypeGet(context.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Returns the IEEE-754 `f64` [`Type`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    #[must_use]
    pub fn float64(context: &'c Context) -> Self {
        #[expect(unsafe_code, reason = "Fetches `f64` `MlirType`.")]
        // SAFETY: `context.to_raw()` is live.
        let raw = unsafe { mlirF64TypeGet(context.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Returns the `index` [`Type`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    #[must_use]
    pub fn index(context: &'c Context) -> Self {
        #[expect(unsafe_code, reason = "Fetches `index` `MlirType`.")]
        // SAFETY: `context.to_raw()` is live.
        let raw = unsafe { mlirIndexTypeGet(context.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Returns the raw `MlirType` handle.
    #[must_use]
    pub const fn to_raw(self) -> MlirType {
        self.raw
    }
}

impl PartialEq for Type<'_> {
    /// Compares `self` and `other` via `mlirTypeEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`Type`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two `MlirType` handles.")]
        // SAFETY: Both `MlirType` handles are valid interned pointers.
        unsafe {
            mlirTypeEqual(self.raw, other.raw)
        }
    }
}

impl Eq for Type<'_> {}

impl Display for Type<'_> {
    /// Formats `self` as textual MLIR syntax.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination [`Formatter`].
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut rendered = String::new();
        #[expect(
            unsafe_code,
            reason = "Formats `MlirType` into `String` via `mlirTypePrint`."
        )]
        // SAFETY: `self.raw` is valid and `rendered` outlives `mlirTypePrint`.
        unsafe {
            mlirTypePrint(
                self.raw,
                Some(collect_string_callback),
                (&raw mut rendered).cast::<c_void>(),
            );
        }
        f.write_str(&rendered)
    }
}

/// Signless integer MLIR type (`i1`, `i8`, `i16`, `i32`, `i64`, `i128`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntegerType<'c> {
    /// Underlying [`Type`].
    ty: Type<'c>,
}

impl<'c> IntegerType<'c> {
    /// Creates a signless integer [`IntegerType`] of `bits` width in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `bits` - Bit width (`>= 1`).
    #[must_use]
    pub fn new(context: &'c Context, bits: c_uint) -> Self {
        #[expect(unsafe_code, reason = "Creates signless integer `MlirType`.")]
        // SAFETY: `context.to_raw()` is live.
        let ty = unsafe { Type::from_raw(mlirIntegerTypeGet(context.to_raw(), bits)) };
        Self { ty }
    }
}

impl<'c> From<IntegerType<'c>> for Type<'c> {
    /// Upcasts `value` into a generic [`Type`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`IntegerType`].
    fn from(value: IntegerType<'c>) -> Self {
        value.ty
    }
}

/// MLIR `FunctionType` (`(inputs...) -> (results...)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionType<'c> {
    /// Underlying [`Type`].
    ty: Type<'c>,
}

impl<'c> FunctionType<'c> {
    /// Creates a [`FunctionType`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `inputs` - Parameter [`Type`] slice.
    /// * `results` - Result [`Type`] slice.
    #[must_use]
    pub fn new(context: &'c Context, inputs: &[Type<'c>], results: &[Type<'c>]) -> Self {
        let raw_inputs: Vec<MlirType> = inputs.iter().map(|t| t.to_raw()).collect();
        let raw_results: Vec<MlirType> = results.iter().map(|t| t.to_raw()).collect();
        let n_in = isize::try_from(raw_inputs.len()).unwrap_or(isize::MAX);
        let n_out = isize::try_from(raw_results.len()).unwrap_or(isize::MAX);
        #[expect(
            unsafe_code,
            reason = "Creates `FunctionType` via `mlirFunctionTypeGet`."
        )]
        // SAFETY: `raw_inputs` and `raw_results` stay live across `mlirFunctionTypeGet`.
        let ty = unsafe {
            Type::from_raw(mlirFunctionTypeGet(
                context.to_raw(),
                n_in,
                raw_inputs.as_ptr(),
                n_out,
                raw_results.as_ptr(),
            ))
        };
        Self { ty }
    }
}

impl<'c> From<FunctionType<'c>> for Type<'c> {
    /// Upcasts `value` into a generic [`Type`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`FunctionType`].
    fn from(value: FunctionType<'c>) -> Self {
        value.ty
    }
}

/// Statically or dynamically shaped `tensor<...>` [`RankedTensorType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankedTensorType<'c> {
    /// Underlying [`Type`].
    ty: Type<'c>,
}

impl<'c> RankedTensorType<'c> {
    /// Creates a [`RankedTensorType`] with `dimensions`, `element_type`, and optional `encoding`.
    ///
    /// # Arguments
    ///
    /// * `dimensions` - Tensor dimension extents (`u64`).
    /// * `element_type` - Scalar element [`Type`].
    /// * `encoding` - Optional tensor encoding [`Attribute`].
    #[must_use]
    pub fn new(
        dimensions: &[u64],
        element_type: Type<'c>,
        encoding: Option<Attribute<'c>>,
    ) -> Self {
        let shape: Vec<i64> = dimensions
            .iter()
            .map(|&d| i64::try_from(d).unwrap_or(i64::MAX))
            .collect();
        let rank = isize::try_from(shape.len()).unwrap_or(isize::MAX);
        let enc_raw = encoding.map_or(MlirAttribute { ptr: ptr::null() }, Attribute::to_raw);
        #[expect(
            unsafe_code,
            reason = "Creates `RankedTensorType` via `mlirRankedTensorTypeGet`."
        )]
        // SAFETY: `shape` slice and `element_type` belong to `'c` and outlive the FFI call.
        let ty = unsafe {
            Type::from_raw(mlirRankedTensorTypeGet(
                rank,
                shape.as_ptr(),
                element_type.to_raw(),
                enc_raw,
            ))
        };
        Self { ty }
    }
}

impl<'c> From<RankedTensorType<'c>> for Type<'c> {
    /// Upcasts `value` into a generic [`Type`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`RankedTensorType`].
    fn from(value: RankedTensorType<'c>) -> Self {
        value.ty
    }
}
