//! Safe lifetime-branded MLIR `Attribute` and typed attribute wrappers.

use core::ffi::{CStr, c_int, c_void};
use std::ffi::CString;
use std::fmt::{self, Display, Formatter};
use std::marker::PhantomData;

use coblang_common::{CoblangError, Result};

use crate::context::Context;
use crate::ir::r#type::{RankedTensorType, Type};
use crate::mlir_c::{
    MlirAttribute, MlirStringRef, mlirAttributeEqual, mlirAttributeGetType,
    mlirAttributeIsADenseI32Array, mlirAttributeIsAInteger, mlirAttributeIsAString,
    mlirAttributeParseGet, mlirAttributePrint, mlirBoolAttrGet, mlirDenseArrayGetNumElements,
    mlirDenseElementsAttrGet, mlirDenseI32ArrayGet, mlirDenseI32ArrayGetElement,
    mlirFlatSymbolRefAttrGet, mlirIntegerAttrGet, mlirIntegerAttrGetValueInt, mlirStringAttrGet,
    mlirStringAttrGetValue, mlirTypeAttrGet, mlirTypeIsAShaped, mlirUnitAttrGet,
};
use crate::string_ref::{StringRef, collect_string_callback};

/// Interned MLIR attribute (`MlirAttribute`).
#[derive(Debug, Clone, Copy)]
pub struct Attribute<'c> {
    /// Underlying C `MlirAttribute`.
    raw: MlirAttribute,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> Attribute<'c> {
    /// Wraps a valid `MlirAttribute` interned in `'c`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirAttribute`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirAttribute` interned in `'c`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Wraps a valid `MlirAttribute` interned in `'c`."
    )]
    pub const unsafe fn from_raw(raw: MlirAttribute) -> Self {
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Parses textual MLIR attribute syntax in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `source` - Textual MLIR attribute syntax.
    #[must_use]
    pub fn parse(context: &'c Context, source: &str) -> Option<Self> {
        let nul_terminated = CString::new(source).ok()?;
        let sref = MlirStringRef {
            data: nul_terminated.as_ptr(),
            length: nul_terminated.as_bytes().len(),
        };
        #[expect(
            unsafe_code,
            reason = "Parses `MlirAttribute` via `mlirAttributeParseGet`."
        )]
        // SAFETY: `context.to_raw()` is live and `nul_terminated` outlives `mlirAttributeParseGet`.
        let raw = unsafe { mlirAttributeParseGet(context.to_raw(), sref) };
        if raw.ptr.is_null() {
            None
        } else {
            Some(Self {
                raw,
                _context: PhantomData,
            })
        }
    }

    /// Parses a known-valid NUL-terminated static MLIR dialect attribute literal without fallible branching.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `literal` - Compile-time valid NUL-terminated MLIR attribute literal (e.g. `c"#llvm.linkage<internal>"`).
    #[must_use]
    pub(crate) fn parse_static_literal(context: &'c Context, literal: &'static CStr) -> Self {
        let sref = MlirStringRef {
            data: literal.as_ptr(),
            length: literal.to_bytes().len(),
        };
        #[expect(
            unsafe_code,
            reason = "Parses static `#llvm.linkage<...>` attribute literal."
        )]
        // SAFETY: `context.to_raw()` has `llvm` dialect loaded and `literal` is NUL-terminated.
        let raw = unsafe { mlirAttributeParseGet(context.to_raw(), sref) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Creates a `unit` [`Attribute`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    #[must_use]
    pub fn unit(context: &'c Context) -> Self {
        #[expect(unsafe_code, reason = "Creates unit `MlirAttribute`.")]
        // SAFETY: `context.to_raw()` is live.
        let raw = unsafe { mlirUnitAttrGet(context.to_raw()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Returns the MLIR [`Type`] of `self`.
    #[must_use]
    pub fn r#type(self) -> Type<'c> {
        #[expect(unsafe_code, reason = "Reads `MlirType` of `MlirAttribute`.")]
        // SAFETY: `self.raw` is a valid `MlirAttribute` interned in `'c`.
        unsafe {
            Type::from_raw(mlirAttributeGetType(self.raw))
        }
    }

    /// Returns the raw `MlirAttribute` handle.
    #[must_use]
    pub const fn to_raw(self) -> MlirAttribute {
        self.raw
    }
}

impl PartialEq for Attribute<'_> {
    /// Compares `self` and `other` via `mlirAttributeEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`Attribute`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two `MlirAttribute` handles.")]
        // SAFETY: Both `MlirAttribute` handles are valid interned pointers.
        unsafe {
            mlirAttributeEqual(self.raw, other.raw)
        }
    }
}

impl Eq for Attribute<'_> {}

impl Display for Attribute<'_> {
    /// Formats `self` as textual MLIR syntax.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination [`Formatter`].
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut rendered = String::new();
        #[expect(
            unsafe_code,
            reason = "Formats `MlirAttribute` into `String` via `mlirAttributePrint`."
        )]
        // SAFETY: `self.raw` is valid and `rendered` outlives `mlirAttributePrint`.
        unsafe {
            mlirAttributePrint(
                self.raw,
                Some(collect_string_callback),
                (&raw mut rendered).cast::<c_void>(),
            );
        }
        f.write_str(&rendered)
    }
}

/// Boolean MLIR attribute (`BoolAttr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoolAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> BoolAttribute<'c> {
    /// Creates a [`BoolAttribute`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `value` - Boolean value.
    #[must_use]
    pub fn new(context: &'c Context, value: bool) -> Self {
        let flag = c_int::from(value);
        #[expect(unsafe_code, reason = "Creates boolean `MlirAttribute`.")]
        // SAFETY: `context.to_raw()` is live.
        let attr = unsafe { Attribute::from_raw(mlirBoolAttrGet(context.to_raw(), flag)) };
        Self { attr }
    }
}

impl<'c> From<BoolAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`BoolAttribute`].
    fn from(value: BoolAttribute<'c>) -> Self {
        value.attr
    }
}

/// Integer MLIR attribute (`IntegerAttr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntegerAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> IntegerAttribute<'c> {
    /// Creates an [`IntegerAttribute`] of `r#type` with signed bit pattern `value`.
    ///
    /// # Arguments
    ///
    /// * `r#type` - Integer or `index` [`Type`].
    /// * `value` - Signed 64-bit integer value.
    #[must_use]
    pub fn new(r#type: Type<'c>, value: i64) -> Self {
        #[expect(unsafe_code, reason = "Creates integer `MlirAttribute`.")]
        // SAFETY: `r#type.to_raw()` is a valid integer/index `MlirType`.
        let attr = unsafe { Attribute::from_raw(mlirIntegerAttrGet(r#type.to_raw(), value)) };
        Self { attr }
    }

    /// Returns the signed 64-bit integer payload of `self`.
    #[must_use]
    pub fn value(&self) -> i64 {
        #[expect(unsafe_code, reason = "Reads `i64` from verified `IntegerAttr`.")]
        // SAFETY: `self.attr` is verified to be an `IntegerAttr`.
        unsafe {
            mlirIntegerAttrGetValueInt(self.attr.to_raw())
        }
    }
}

impl<'c> From<IntegerAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`IntegerAttribute`].
    fn from(value: IntegerAttribute<'c>) -> Self {
        value.attr
    }
}

impl<'c> TryFrom<Attribute<'c>> for IntegerAttribute<'c> {
    /// Unified workspace error returned on attribute downcast mismatch.
    type Error = CoblangError;

    /// Downcasts `attr` into an [`IntegerAttribute`].
    ///
    /// # Arguments
    ///
    /// * `attr` - Candidate [`Attribute`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `attr` is not an `IntegerAttr`.
    fn try_from(attr: Attribute<'c>) -> Result<Self> {
        #[expect(unsafe_code, reason = "Checks `mlirAttributeIsAInteger` predicate.")]
        // SAFETY: `attr.to_raw()` is a valid `MlirAttribute`.
        let ok = unsafe { mlirAttributeIsAInteger(attr.to_raw()) };
        if ok {
            Ok(Self { attr })
        } else {
            Err(CoblangError::MlirIrBuild {
                construct: coblang_common::MlirBuildConstruct::IntegerAttributeTryFrom,
                message: format!("attribute `{attr}` is not an IntegerAttr"),
            })
        }
    }
}

/// UTF-8 / byte-string MLIR attribute (`StringAttr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StringAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> StringAttribute<'c> {
    /// Creates a [`StringAttribute`] in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `value` - String payload.
    #[must_use]
    pub fn new(context: &'c Context, value: &str) -> Self {
        #[expect(unsafe_code, reason = "Creates `StringAttr` in `MlirContext`.")]
        // SAFETY: `context.to_raw()` is live and `MlirStringRef::from_str(value)` outlives the call.
        let attr = unsafe {
            Attribute::from_raw(mlirStringAttrGet(
                context.to_raw(),
                MlirStringRef::from_str(value),
            ))
        };
        Self { attr }
    }

    /// Returns the UTF-8 string slice stored in `self` (or `""` if raw bytes are non-UTF-8).
    #[must_use]
    pub fn value(&self) -> &'c str {
        #[expect(
            unsafe_code,
            reason = "Reads `MlirStringRef` from verified `StringAttr`."
        )]
        // SAFETY: `self.attr` is a verified `StringAttr` interned in `'c`.
        let raw_str = unsafe { StringRef::from_raw(mlirStringAttrGetValue(self.attr.to_raw())) };
        raw_str.as_str().unwrap_or("")
    }
}

impl<'c> From<StringAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`StringAttribute`].
    fn from(value: StringAttribute<'c>) -> Self {
        value.attr
    }
}

impl<'c> TryFrom<Attribute<'c>> for StringAttribute<'c> {
    /// Unified workspace error returned on attribute downcast mismatch.
    type Error = CoblangError;

    /// Downcasts `attr` into a [`StringAttribute`].
    ///
    /// # Arguments
    ///
    /// * `attr` - Candidate [`Attribute`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `attr` is not a `StringAttr`.
    fn try_from(attr: Attribute<'c>) -> Result<Self> {
        #[expect(unsafe_code, reason = "Checks `mlirAttributeIsAString` predicate.")]
        // SAFETY: `attr.to_raw()` is a valid `MlirAttribute`.
        let ok = unsafe { mlirAttributeIsAString(attr.to_raw()) };
        if ok {
            Ok(Self { attr })
        } else {
            Err(CoblangError::MlirIrBuild {
                construct: coblang_common::MlirBuildConstruct::StringAttributeTryFrom,
                message: format!("attribute `{attr}` is not a StringAttr"),
            })
        }
    }
}

/// Type-wrapping MLIR attribute (`TypeAttr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> TypeAttribute<'c> {
    /// Wraps `r#type` as a [`TypeAttribute`].
    ///
    /// # Arguments
    ///
    /// * `r#type` - Wrapped [`Type`].
    #[must_use]
    pub fn new(r#type: Type<'c>) -> Self {
        #[expect(unsafe_code, reason = "Creates `TypeAttr` from `MlirType`.")]
        // SAFETY: `r#type.to_raw()` is a valid `MlirType`.
        let attr = unsafe { Attribute::from_raw(mlirTypeAttrGet(r#type.to_raw())) };
        Self { attr }
    }
}

impl<'c> From<TypeAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`TypeAttribute`].
    fn from(value: TypeAttribute<'c>) -> Self {
        value.attr
    }
}

/// Flat symbol reference attribute (`@sym`, `FlatSymbolRefAttr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlatSymbolRefAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> FlatSymbolRefAttribute<'c> {
    /// Creates a [`FlatSymbolRefAttribute`] referencing `symbol` in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `symbol` - Symbol identifier without leading `@`.
    #[must_use]
    pub fn new(context: &'c Context, symbol: &str) -> Self {
        #[expect(unsafe_code, reason = "Creates `FlatSymbolRefAttr` in `MlirContext`.")]
        // SAFETY: `context.to_raw()` is live and `MlirStringRef::from_str(symbol)` outlives the call.
        let attr = unsafe {
            Attribute::from_raw(mlirFlatSymbolRefAttrGet(
                context.to_raw(),
                MlirStringRef::from_str(symbol),
            ))
        };
        Self { attr }
    }
}

impl<'c> From<FlatSymbolRefAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`FlatSymbolRefAttribute`].
    fn from(value: FlatSymbolRefAttribute<'c>) -> Self {
        value.attr
    }
}

/// Dense `i32` array attribute (`array<i32: ...>`, `DenseI32ArrayAttr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenseI32ArrayAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> DenseI32ArrayAttribute<'c> {
    /// Creates a [`DenseI32ArrayAttribute`] from `values` in `context`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `values` - Slice of `i32` elements.
    #[must_use]
    pub fn new(context: &'c Context, values: &[i32]) -> Self {
        let len = isize::try_from(values.len()).unwrap_or(isize::MAX);
        #[expect(unsafe_code, reason = "Creates `DenseI32ArrayAttr` in `MlirContext`.")]
        // SAFETY: `context.to_raw()` is live and `values` outlives `mlirDenseI32ArrayGet`.
        let attr = unsafe {
            Attribute::from_raw(mlirDenseI32ArrayGet(context.to_raw(), len, values.as_ptr()))
        };
        Self { attr }
    }

    /// Returns the number of `i32` elements in `self`.
    #[must_use]
    pub fn len(&self) -> usize {
        #[expect(unsafe_code, reason = "Queries element count of `DenseI32ArrayAttr`.")]
        // SAFETY: `self.attr` is a verified `DenseI32ArrayAttr`.
        let count = unsafe { mlirDenseArrayGetNumElements(self.attr.to_raw()) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns `true` when `self` contains zero elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads element `index` of `self`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based element index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.len()`.
    pub fn element(&self, index: usize) -> Result<i32> {
        if index >= self.len() {
            return Err(CoblangError::MlirIrBuild {
                construct: coblang_common::MlirBuildConstruct::DenseI32ArrayAttributeElement,
                message: format!("index {index} out of bounds for length {}", self.len()),
            });
        }
        let pos = isize::try_from(index).unwrap_or(0);
        #[expect(
            unsafe_code,
            reason = "Reads in-bounds `i32` from `DenseI32ArrayAttr`."
        )]
        // SAFETY: `index < self.len()` verified above.
        Ok(unsafe { mlirDenseI32ArrayGetElement(self.attr.to_raw(), pos) })
    }
}

impl<'c> From<DenseI32ArrayAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`DenseI32ArrayAttribute`].
    fn from(value: DenseI32ArrayAttribute<'c>) -> Self {
        value.attr
    }
}

impl<'c> TryFrom<Attribute<'c>> for DenseI32ArrayAttribute<'c> {
    /// Unified workspace error returned on attribute downcast mismatch.
    type Error = CoblangError;

    /// Downcasts `attr` into a [`DenseI32ArrayAttribute`].
    ///
    /// # Arguments
    ///
    /// * `attr` - Candidate [`Attribute`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `attr` is not a `DenseI32ArrayAttr`.
    fn try_from(attr: Attribute<'c>) -> Result<Self> {
        #[expect(
            unsafe_code,
            reason = "Checks `mlirAttributeIsADenseI32Array` predicate."
        )]
        // SAFETY: `attr.to_raw()` is a valid `MlirAttribute`.
        let ok = unsafe { mlirAttributeIsADenseI32Array(attr.to_raw()) };
        if ok {
            Ok(Self { attr })
        } else {
            Err(CoblangError::MlirIrBuild {
                construct: coblang_common::MlirBuildConstruct::DenseI32ArrayAttributeTryFrom,
                message: format!("attribute `{attr}` is not a DenseI32ArrayAttr"),
            })
        }
    }
}

/// Dense tensor elements attribute (`dense<[...]> : tensor<...>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenseElementsAttribute<'c> {
    /// Underlying [`Attribute`].
    attr: Attribute<'c>,
}

impl<'c> DenseElementsAttribute<'c> {
    /// Creates a [`DenseElementsAttribute`] over `shaped_type` and `elements`.
    ///
    /// # Arguments
    ///
    /// * `shaped_type` - Shaped [`Type`] (such as `RankedTensorType`).
    /// * `elements` - Element [`Attribute`] slice (either `1` splat element or matching shaped count).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `shaped_type` is not a `ShapedType`.
    pub fn new(shaped_type: Type<'c>, elements: &[Attribute<'c>]) -> Result<Self> {
        #[expect(
            unsafe_code,
            reason = "Checks `mlirTypeIsAShaped` predicate before FFI call."
        )]
        // SAFETY: `shaped_type.to_raw()` is a valid `MlirType`.
        let is_shaped = unsafe { mlirTypeIsAShaped(shaped_type.to_raw()) };
        if !is_shaped {
            return Err(CoblangError::MlirIrBuild {
                construct: coblang_common::MlirBuildConstruct::DenseElementsAttributeNew,
                message: format!("type `{shaped_type}` is not a ShapedType"),
            });
        }
        let raw_elems: Vec<MlirAttribute> = elements.iter().map(|a| a.to_raw()).collect();
        let count = isize::try_from(raw_elems.len()).unwrap_or(isize::MAX);
        #[expect(
            unsafe_code,
            reason = "Creates `DenseElementsAttr` via `mlirDenseElementsAttrGet`."
        )]
        // SAFETY: `shaped_type` is verified `ShapedType` and `raw_elems` outlives the call.
        let attr = unsafe {
            Attribute::from_raw(mlirDenseElementsAttrGet(
                shaped_type.to_raw(),
                count,
                raw_elems.as_ptr(),
            ))
        };
        Ok(Self { attr })
    }

    /// Creates a [`DenseElementsAttribute`] directly from a statically-shaped [`RankedTensorType`].
    ///
    /// # Arguments
    ///
    /// * `tensor_type` - Shaped [`RankedTensorType`] describing tensor rank and element type.
    /// * `elements` - Element [`Attribute`] slice matching `tensor_type` capacity (or 1 splat element).
    #[must_use]
    pub fn from_ranked_tensor(
        tensor_type: RankedTensorType<'c>,
        elements: &[Attribute<'c>],
    ) -> Self {
        let shaped_type: Type<'c> = tensor_type.into();
        let raw_elems: Vec<MlirAttribute> = elements.iter().map(|a| a.to_raw()).collect();
        let count = isize::try_from(raw_elems.len()).unwrap_or(isize::MAX);
        #[expect(
            unsafe_code,
            reason = "Creates `DenseElementsAttr` from a statically-verified `RankedTensorType`."
        )]
        // SAFETY: `RankedTensorType` is always a valid `ShapedType` and `raw_elems` outlives the call.
        let attr = unsafe {
            Attribute::from_raw(mlirDenseElementsAttrGet(
                shaped_type.to_raw(),
                count,
                raw_elems.as_ptr(),
            ))
        };
        Self { attr }
    }
}

impl<'c> From<DenseElementsAttribute<'c>> for Attribute<'c> {
    /// Upcasts `value` into a generic [`Attribute`].
    ///
    /// # Arguments
    ///
    /// * `value` - Source [`DenseElementsAttribute`].
    fn from(value: DenseElementsAttribute<'c>) -> Self {
        value.attr
    }
}
