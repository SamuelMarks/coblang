//! Safe lifetime-branded MLIR `Operation`, `OperationRef`, `OperationRefMut`, `OperationResult`, and `OperationBuilder`.

use core::ffi::c_void;
use std::fmt::{self, Display, Formatter};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};

use coblang_common::{CoblangError, Result};

use crate::context::Context;
use crate::ir::attribute::Attribute;
use crate::ir::block::Block;
use crate::ir::identifier::Identifier;
use crate::ir::location::Location;
use crate::ir::region::{Region, RegionRef};
use crate::ir::r#type::Type;
use crate::ir::value::{Value, ValueLike};
use crate::mlir_c::{
    MlirBlock, MlirNamedAttribute, MlirOperation, MlirOperationState, MlirRegion, MlirStringRef,
    MlirType, MlirValue, mlirOperationClone, mlirOperationCreate, mlirOperationDestroy,
    mlirOperationEqual, mlirOperationGetAttribute, mlirOperationGetAttributeByName,
    mlirOperationGetBlock, mlirOperationGetLocation, mlirOperationGetName,
    mlirOperationGetNextInBlock, mlirOperationGetNumAttributes, mlirOperationGetNumOperands,
    mlirOperationGetNumRegions, mlirOperationGetNumResults, mlirOperationGetOperand,
    mlirOperationGetRegion, mlirOperationGetResult, mlirOperationPrint,
    mlirOperationRemoveFromParent, mlirOperationSetAttributeByName,
    mlirOperationStateAddAttributes, mlirOperationStateAddOperands,
    mlirOperationStateAddOwnedRegions, mlirOperationStateAddResults,
    mlirOperationStateAddSuccessors, mlirOperationStateEnableResultTypeInference,
    mlirOperationStateGet, mlirOperationVerify,
};
use crate::string_ref::collect_string_callback;

/// SSA result handle (`MlirValue`) produced by an operation.
#[derive(Debug, Clone, Copy)]
pub struct OperationResult<'c, 'a> {
    /// Underlying C `MlirValue`.
    raw: MlirValue,
    /// Ties `self` to `'c` and `'a`.
    _marker: PhantomData<(&'c Context, &'a ())>,
}

impl<'c> ValueLike<'c> for OperationResult<'c, '_> {
    /// Returns the raw `MlirValue` handle.
    fn to_raw(&self) -> MlirValue {
        self.raw
    }
}

impl<'c, 'a> From<OperationResult<'c, 'a>> for Value<'c, 'a> {
    /// Upcasts `res` into a generic SSA [`Value`].
    ///
    /// # Arguments
    ///
    /// * `res` - Source [`OperationResult`].
    fn from(res: OperationResult<'c, 'a>) -> Self {
        #[expect(unsafe_code, reason = "Converts `OperationResult` into `Value`.")]
        // SAFETY: `res.raw` is a valid `MlirValue` for `'c` and `'a`.
        unsafe {
            Self::from_raw(res.raw)
        }
    }
}

/// Read-only inspection trait shared across [`Operation`], [`OperationRef`], and [`OperationRefMut`].
pub trait OperationLike<'c, 'a> {
    /// Returns the raw `MlirOperation` handle.
    #[must_use]
    fn to_raw(&self) -> MlirOperation;

    /// Returns the dialect-qualified [`Identifier`] of `self`.
    #[must_use]
    fn name(&self) -> Identifier<'c> {
        #[expect(unsafe_code, reason = "Reads `mlirOperationGetName`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirOperation` in `'c`.
        unsafe {
            Identifier::from_raw(mlirOperationGetName(self.to_raw()))
        }
    }

    /// Returns the source [`Location`] attached to `self`.
    #[must_use]
    fn location(&self) -> Location<'c> {
        #[expect(unsafe_code, reason = "Reads `mlirOperationGetLocation`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirOperation` in `'c`.
        unsafe {
            Location::from_raw(mlirOperationGetLocation(self.to_raw()))
        }
    }

    /// Returns the number of SSA operands consumed by `self`.
    #[must_use]
    fn operand_count(&self) -> usize {
        #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumOperands`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirOperation`.
        let count = unsafe { mlirOperationGetNumOperands(self.to_raw()) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns operand `index` of `self`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based operand index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.operand_count()`.
    fn operand(&self, index: usize) -> Result<Value<'c, 'a>> {
        let raw = raw_op_operand(self.to_raw(), index)?;
        #[expect(unsafe_code, reason = "Wraps validated operand `MlirValue`.")]
        // SAFETY: `raw` is a valid in-bounds operand `MlirValue`.
        Ok(unsafe { Value::from_raw(raw) })
    }

    /// Returns the number of SSA results produced by `self`.
    #[must_use]
    fn result_count(&self) -> usize {
        #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumResults`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirOperation`.
        let count = unsafe { mlirOperationGetNumResults(self.to_raw()) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns result `index` of `self`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based result index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.result_count()`.
    fn result(&self, index: usize) -> Result<OperationResult<'c, 'a>> {
        let raw = raw_op_result(self.to_raw(), index)?;
        Ok(OperationResult {
            raw,
            _marker: PhantomData,
        })
    }

    /// Returns the number of nested regions attached to `self`.
    #[must_use]
    fn region_count(&self) -> usize {
        #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumRegions`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirOperation`.
        let count = unsafe { mlirOperationGetNumRegions(self.to_raw()) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns region `index` attached to `self`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based region index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.region_count()`.
    fn region(&self, index: usize) -> Result<RegionRef<'c, 'a>> {
        let raw = raw_op_region(self.to_raw(), index)?;
        #[expect(unsafe_code, reason = "Wraps validated `MlirRegion`.")]
        // SAFETY: `raw` is a valid in-bounds `MlirRegion`.
        Ok(unsafe { RegionRef::from_raw(raw) })
    }

    /// Looks up named attribute `name` on `self`.
    ///
    /// # Arguments
    ///
    /// * `name` - Attribute key name.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `name` is not present on `self`.
    fn attribute(&self, name: &str) -> Result<Attribute<'c>> {
        raw_op_attribute(self.to_raw(), name)
    }

    /// Returns `true` when named attribute `name` is present on `self`.
    ///
    /// # Arguments
    ///
    /// * `name` - Attribute key name.
    #[must_use]
    fn has_attribute(&self, name: &str) -> bool {
        self.attribute(name).is_ok()
    }

    /// Iterates over all `(Identifier, Attribute)` pairs attached to `self`.
    fn attributes(&self) -> std::vec::IntoIter<(Identifier<'c>, Attribute<'c>)> {
        raw_op_attributes(self.to_raw())
    }

    /// Returns the next sibling operation in the enclosing block, if any.
    #[must_use]
    fn next_in_block(&self) -> Option<OperationRef<'c, 'a>> {
        let next_raw = raw_next_operation_in_block(self.to_raw());
        #[expect(
            unsafe_code,
            reason = "Wraps nullable `MlirOperation` returned by `raw_next_operation_in_block`."
        )]
        // SAFETY: `next_raw` is either null or a valid sibling `MlirOperation` in the same `'a` block.
        unsafe {
            OperationRef::from_option_raw(next_raw)
        }
    }

    /// Runs MLIR's structural verifier on `self` and all nested regions.
    #[must_use]
    fn verify(&self) -> bool {
        #[expect(
            unsafe_code,
            reason = "Verifies `MlirOperation` via `mlirOperationVerify`."
        )]
        // SAFETY: `self.to_raw()` is a valid `MlirOperation`.
        unsafe {
            mlirOperationVerify(self.to_raw())
        }
    }
}

/// Mutation trait for operations (`set_attribute`, `remove_from_parent`).
pub trait OperationMutLike<'c> {
    /// Assigns named attribute `name` = `attribute` on `self`.
    ///
    /// # Arguments
    ///
    /// * `name` - Attribute key name.
    /// * `attribute` - Attribute value.
    fn set_attribute(&mut self, name: &str, attribute: Attribute<'c>);

    /// Unlinks `self` from its parent block and returns ownership as an [`Operation`].
    fn remove_from_parent(self) -> Operation<'c>;
}

/// Owned unparented MLIR operation (`MlirOperation`).
#[repr(transparent)]
#[derive(Debug)]
pub struct Operation<'c> {
    /// Underlying C `MlirOperation`.
    raw: MlirOperation,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl Operation<'_> {
    /// Wraps an owned unparented `MlirOperation`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Owned `MlirOperation`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null unparented `MlirOperation` belonging to `'c`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps an owned `MlirOperation`.")]
    pub const unsafe fn from_raw(raw: MlirOperation) -> Self {
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Consumes `self` and transfers ownership of the underlying `MlirOperation`.
    #[must_use]
    pub const fn into_raw(self) -> MlirOperation {
        let raw = self.raw;
        let _consumed = ManuallyDrop::new(self);
        raw
    }
}

impl Clone for Operation<'_> {
    /// Deep-clones `self` into a new unparented [`Operation`].
    fn clone(&self) -> Self {
        #[expect(
            unsafe_code,
            reason = "Clones `MlirOperation` via `mlirOperationClone`."
        )]
        // SAFETY: `self.raw` is a valid `MlirOperation`.
        let cloned = unsafe { mlirOperationClone(self.raw) };
        Self {
            raw: cloned,
            _context: PhantomData,
        }
    }
}

impl<'c: 'a, 'a> OperationLike<'c, 'a> for Operation<'c> {
    /// Returns the raw `MlirOperation` handle.
    fn to_raw(&self) -> MlirOperation {
        self.raw
    }
}

impl<'c> OperationMutLike<'c> for Operation<'c> {
    /// Assigns named attribute `name` = `attribute` on `self`.
    ///
    /// # Arguments
    ///
    /// * `name` - Attribute key name.
    /// * `attribute` - Attribute value.
    fn set_attribute(&mut self, name: &str, attribute: Attribute<'c>) {
        #[expect(unsafe_code, reason = "Mutates attribute on owned `MlirOperation`.")]
        // SAFETY: `self.raw` is valid and `MlirStringRef::from_str(name)` outlives the call.
        unsafe {
            mlirOperationSetAttributeByName(
                self.raw,
                MlirStringRef::from_str(name),
                attribute.to_raw(),
            );
        }
    }

    /// Detaches `self` from any parent block and returns ownership.
    fn remove_from_parent(self) -> Self {
        #[expect(
            unsafe_code,
            reason = "Calls `mlirOperationRemoveFromParent` and returns owned `Operation`."
        )]
        // SAFETY: Safe no-op/unlink on `self.raw`; `self` retains ownership.
        unsafe {
            mlirOperationRemoveFromParent(self.raw);
        }
        self
    }
}

impl PartialEq for Operation<'_> {
    /// Compares `self` and `other` via `mlirOperationEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`Operation`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two `MlirOperation` handles.")]
        // SAFETY: Both `MlirOperation` handles are valid pointers.
        unsafe {
            mlirOperationEqual(self.raw, other.raw)
        }
    }
}

impl Eq for Operation<'_> {}

impl Display for Operation<'_> {
    /// Formats `self` as textual MLIR syntax.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination [`Formatter`].
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut rendered = String::new();
        #[expect(
            unsafe_code,
            reason = "Formats `MlirOperation` into `String` via `mlirOperationPrint`."
        )]
        // SAFETY: `self.raw` is valid and `rendered` outlives `mlirOperationPrint`.
        unsafe {
            mlirOperationPrint(
                self.raw,
                Some(collect_string_callback),
                (&raw mut rendered).cast::<c_void>(),
            );
        }
        f.write_str(&rendered)
    }
}

impl Drop for Operation<'_> {
    /// Releases the unparented `MlirOperation`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Disposes unparented `MlirOperation` in `Drop`.")]
        // SAFETY: `self.raw` is an unparented owned `MlirOperation`.
        unsafe {
            mlirOperationDestroy(self.raw);
        }
    }
}

/// Borrowed reference to a parented [`Operation`] inside a block or module.
#[repr(transparent)]
#[derive(Debug, Clone, Copy)]
pub struct OperationRef<'c, 'a> {
    /// Underlying C `MlirOperation`.
    raw: MlirOperation,
    /// Ties `self` to `'a` and `'c`.
    _reference: PhantomData<&'a Operation<'c>>,
}

impl<'c, 'a> OperationRef<'c, 'a> {
    /// Wraps a non-null borrowed `MlirOperation`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirOperation`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirOperation` live for `'a`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps a borrowed non-null `MlirOperation`.")]
    pub const unsafe fn from_raw(raw: MlirOperation) -> Self {
        Self {
            raw,
            _reference: PhantomData,
        }
    }

    /// Wraps a possibly-null `MlirOperation` into `Option<OperationRef>`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `MlirOperation` (null when absent).
    ///
    /// # Safety
    ///
    /// If non-null, `raw` must be valid for `'a`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Converts nullable `MlirOperation` into `Option<OperationRef>`."
    )]
    pub const unsafe fn from_option_raw(raw: MlirOperation) -> Option<Self> {
        if raw.ptr.is_null() {
            None
        } else {
            Some(Self {
                raw,
                _reference: PhantomData,
            })
        }
    }

    /// Returns the raw `MlirOperation` handle.
    #[must_use]
    pub const fn to_raw(self) -> MlirOperation {
        self.raw
    }

    /// Returns result `index` preserving lifetime `'a`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based result index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.result_count()`.
    pub fn result(self, index: usize) -> Result<OperationResult<'c, 'a>> {
        <Self as OperationLike<'c, 'a>>::result(&self, index)
    }

    /// Returns operand `index` preserving lifetime `'a`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based operand index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.operand_count()`.
    pub fn operand(self, index: usize) -> Result<Value<'c, 'a>> {
        <Self as OperationLike<'c, 'a>>::operand(&self, index)
    }

    /// Returns region `index` preserving lifetime `'a`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based region index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.region_count()`.
    pub fn region(self, index: usize) -> Result<RegionRef<'c, 'a>> {
        <Self as OperationLike<'c, 'a>>::region(&self, index)
    }

    /// Assigns named attribute `name` = `attribute` on this in-block operation.
    ///
    /// # Arguments
    ///
    /// * `name` - Attribute key name.
    /// * `attribute` - Attribute value.
    pub fn set_attribute(&self, name: &str, attribute: Attribute<'c>) {
        #[expect(unsafe_code, reason = "Updates attribute on parented `MlirOperation`.")]
        // SAFETY: `self.raw` is a live `MlirOperation` and `name` outlives the call.
        unsafe {
            mlirOperationSetAttributeByName(
                self.raw,
                MlirStringRef::from_str(name),
                attribute.to_raw(),
            );
        }
    }

    /// Unlinks this operation from its parent block and returns ownership as an [`Operation`].
    #[must_use]
    pub fn remove_from_parent(self) -> Operation<'c> {
        #[expect(
            unsafe_code,
            reason = "Detaches `MlirOperation` from parent block and transfers ownership."
        )]
        // SAFETY: `self.raw` is parented in a block; `mlirOperationRemoveFromParent` detaches it cleanly.
        unsafe {
            mlirOperationRemoveFromParent(self.raw);
            Operation::from_raw(self.raw)
        }
    }
}

impl<'c: 'a, 'a> OperationLike<'c, 'a> for OperationRef<'c, 'a> {
    /// Returns the raw `MlirOperation` handle.
    fn to_raw(&self) -> MlirOperation {
        self.raw
    }
}

impl<'c> Deref for OperationRef<'c, '_> {
    /// Dereferenced owned-view target type.
    type Target = Operation<'c>;

    /// Borrows `self` as `&Operation<'c>`.
    fn deref(&self) -> &Self::Target {
        #[expect(
            unsafe_code,
            reason = "Sound `#[repr(transparent)]` borrow of `OperationRef` as `&Operation`."
        )]
        // SAFETY: Both `OperationRef<'c, '_>` and `Operation<'c>` are `#[repr(transparent)]` around `MlirOperation`.
        unsafe {
            &*(&raw const self.raw).cast::<Operation<'c>>()
        }
    }
}

impl PartialEq for OperationRef<'_, '_> {
    /// Compares `self` and `other` via `mlirOperationEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`OperationRef`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two borrowed `MlirOperation` handles.")]
        // SAFETY: Both `MlirOperation` handles are valid pointers.
        unsafe {
            mlirOperationEqual(self.raw, other.raw)
        }
    }
}

impl Eq for OperationRef<'_, '_> {}

impl Display for OperationRef<'_, '_> {
    /// Formats `self` as textual MLIR syntax.
    ///
    /// # Arguments
    ///
    /// * `f` - Destination [`Formatter`].
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&**self, f)
    }
}

/// Mutable borrowed reference to a parented [`Operation`].
#[repr(transparent)]
#[derive(Debug)]
pub struct OperationRefMut<'c, 'a> {
    /// Underlying C `MlirOperation`.
    raw: MlirOperation,
    /// Ties `self` to `'a` and `'c`.
    _reference: PhantomData<&'a mut Operation<'c>>,
}

impl OperationRefMut<'_, '_> {
    /// Wraps a non-null mutably borrowed `MlirOperation`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirOperation`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirOperation` uniquely borrowed for `'a`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps a mutably borrowed `MlirOperation`.")]
    pub const unsafe fn from_raw(raw: MlirOperation) -> Self {
        Self {
            raw,
            _reference: PhantomData,
        }
    }

    /// Wraps a possibly-null `MlirOperation` into `Option<OperationRefMut>`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `MlirOperation` (null when absent).
    ///
    /// # Safety
    ///
    /// If non-null, `raw` must be valid for `'a`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Converts nullable `MlirOperation` into `Option<OperationRefMut>`."
    )]
    pub const unsafe fn from_option_raw(raw: MlirOperation) -> Option<Self> {
        if raw.ptr.is_null() {
            None
        } else {
            Some(Self {
                raw,
                _reference: PhantomData,
            })
        }
    }

    /// Returns the next sibling operation in the enclosing block as a mutable reference, if any.
    #[must_use]
    pub fn next_in_block_mut(&mut self) -> Option<Self> {
        let next_raw = raw_next_operation_in_block(self.raw);
        #[expect(
            unsafe_code,
            reason = "Wraps nullable `MlirOperation` returned by `raw_next_operation_in_block`."
        )]
        // SAFETY: `self.raw` is uniquely borrowed in `'a`, so its sibling in `'a` is valid.
        unsafe {
            Self::from_option_raw(next_raw)
        }
    }
}

/// Returns the next sibling `MlirOperation` in `raw_op`'s parent block, or a null `MlirOperation`
/// when `raw_op` is unparented or is the final operation in its block.
///
/// # Arguments
///
/// * `raw_op` - Valid `MlirOperation` handle.
fn raw_next_operation_in_block(raw_op: MlirOperation) -> MlirOperation {
    #[expect(
        unsafe_code,
        reason = "Queries `mlirOperationGetBlock` before `mlirOperationGetNextInBlock`."
    )]
    // SAFETY: `raw_op` is a valid `MlirOperation`; `mlirOperationGetBlock` returns null when unparented.
    unsafe {
        if mlirOperationGetBlock(raw_op).ptr.is_null() {
            MlirOperation {
                ptr: std::ptr::null_mut(),
            }
        } else {
            mlirOperationGetNextInBlock(raw_op)
        }
    }
}

impl<'c: 'a, 'a> OperationLike<'c, 'a> for OperationRefMut<'c, 'a> {
    /// Returns the raw `MlirOperation` handle.
    fn to_raw(&self) -> MlirOperation {
        self.raw
    }
}

impl<'c> OperationMutLike<'c> for OperationRefMut<'c, '_> {
    /// Assigns named attribute `name` = `attribute` on `self`.
    ///
    /// # Arguments
    ///
    /// * `name` - Attribute key name.
    /// * `attribute` - Attribute value.
    fn set_attribute(&mut self, name: &str, attribute: Attribute<'c>) {
        #[expect(
            unsafe_code,
            reason = "Mutates attribute on mutably borrowed `MlirOperation`."
        )]
        // SAFETY: `self.raw` is uniquely borrowed and `name` outlives the call.
        unsafe {
            mlirOperationSetAttributeByName(
                self.raw,
                MlirStringRef::from_str(name),
                attribute.to_raw(),
            );
        }
    }

    /// Detaches `self` from its parent block and returns ownership.
    fn remove_from_parent(self) -> Operation<'c> {
        #[expect(
            unsafe_code,
            reason = "Detaches mutably borrowed `MlirOperation` from parent block."
        )]
        // SAFETY: Detaches `self.raw` from its parent block and transfers ownership.
        unsafe {
            mlirOperationRemoveFromParent(self.raw);
            Operation::from_raw(self.raw)
        }
    }
}

impl<'c> Deref for OperationRefMut<'c, '_> {
    /// Dereferenced owned-view target type.
    type Target = Operation<'c>;

    /// Borrows `self` as `&Operation<'c>`.
    fn deref(&self) -> &Self::Target {
        #[expect(
            unsafe_code,
            reason = "Sound `#[repr(transparent)]` borrow of `OperationRefMut` as `&Operation`."
        )]
        // SAFETY: Both `OperationRefMut<'c, '_>` and `Operation<'c>` are `#[repr(transparent)]` around `MlirOperation`.
        unsafe {
            &*(&raw const self.raw).cast::<Operation<'c>>()
        }
    }
}

impl DerefMut for OperationRefMut<'_, '_> {
    /// Mutably borrows `self` as `&mut Operation<'_>`.
    fn deref_mut(&mut self) -> &mut Self::Target {
        #[expect(
            unsafe_code,
            reason = "Sound `#[repr(transparent)]` mutable borrow of `OperationRefMut` as `&mut Operation`."
        )]
        // SAFETY: Both `OperationRefMut<'c, '_>` and `Operation<'c>` are `#[repr(transparent)]` around `MlirOperation`.
        unsafe {
            &mut *(&raw mut self.raw).cast::<Operation<'_>>()
        }
    }
}

/// Staged builder constructing an [`Operation`] via `MlirOperationState`.
#[derive(Debug)]
pub struct OperationBuilder<'c> {
    /// Underlying C `MlirOperationState`.
    state: MlirOperationState,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> OperationBuilder<'c> {
    /// Begins building an operation named `name` at `location`.
    ///
    /// # Arguments
    ///
    /// * `name` - Dialect-qualified operation name (e.g. `"arith.addi"`, `"cobol.move"`).
    /// * `location` - Source [`Location`].
    #[must_use]
    pub fn new(name: &str, location: Location<'c>) -> Self {
        #[expect(
            unsafe_code,
            reason = "Initializes `MlirOperationState` via `mlirOperationStateGet`."
        )]
        // SAFETY: `mlirOperationStateGet` copies/interns `name` on creation with `location`'s context.
        let state =
            unsafe { mlirOperationStateGet(MlirStringRef::from_str(name), location.to_raw()) };
        Self {
            state,
            _context: PhantomData,
        }
    }

    /// Appends SSA `operands` to `self`.
    ///
    /// # Arguments
    ///
    /// * `operands` - Slice of input [`Value`]s.
    #[must_use]
    pub fn add_operands(mut self, operands: &[Value<'c, '_>]) -> Self {
        if !operands.is_empty() {
            let raw: Vec<MlirValue> = operands.iter().map(ValueLike::to_raw).collect();
            let count = isize::try_from(raw.len()).unwrap_or(isize::MAX);
            #[expect(unsafe_code, reason = "Appends operands to `MlirOperationState`.")]
            // SAFETY: `raw` outlives `mlirOperationStateAddOperands`, which copies into `self.state`.
            unsafe {
                mlirOperationStateAddOperands(&raw mut self.state, count, raw.as_ptr());
            }
        }
        self
    }

    /// Appends result `results` types to `self`.
    ///
    /// # Arguments
    ///
    /// * `results` - Slice of result [`Type`]s.
    #[must_use]
    pub fn add_results(mut self, results: &[Type<'c>]) -> Self {
        if !results.is_empty() {
            let raw: Vec<MlirType> = results.iter().map(|t| t.to_raw()).collect();
            let count = isize::try_from(raw.len()).unwrap_or(isize::MAX);
            #[expect(unsafe_code, reason = "Appends result types to `MlirOperationState`.")]
            // SAFETY: `raw` outlives `mlirOperationStateAddResults`, which copies into `self.state`.
            unsafe {
                mlirOperationStateAddResults(&raw mut self.state, count, raw.as_ptr());
            }
        }
        self
    }

    /// Appends named `attributes` to `self`.
    ///
    /// # Arguments
    ///
    /// * `attributes` - Slice of `(Identifier, Attribute)` pairs.
    #[must_use]
    pub fn add_attributes(mut self, attributes: &[(Identifier<'c>, Attribute<'c>)]) -> Self {
        if !attributes.is_empty() {
            let raw: Vec<MlirNamedAttribute> = attributes
                .iter()
                .map(|(id, attr)| MlirNamedAttribute {
                    name: id.to_raw(),
                    attribute: attr.to_raw(),
                })
                .collect();
            let count = isize::try_from(raw.len()).unwrap_or(isize::MAX);
            #[expect(
                unsafe_code,
                reason = "Appends named attributes to `MlirOperationState`."
            )]
            // SAFETY: `raw` outlives `mlirOperationStateAddAttributes`, which copies into `self.state`.
            unsafe {
                mlirOperationStateAddAttributes(&raw mut self.state, count, raw.as_ptr());
            }
        }
        self
    }

    /// Transfers owned `regions` into `self`.
    ///
    /// # Arguments
    ///
    /// * `regions` - Iterable of owned [`Region`]s.
    #[must_use]
    pub fn add_regions<I>(mut self, regions: I) -> Self
    where
        I: IntoIterator<Item = Region<'c>>,
    {
        let raw: Vec<MlirRegion> = regions.into_iter().map(Region::into_raw).collect();
        self.append_raw_regions(&raw);
        self
    }

    /// Transfers non-empty `raw` `MlirRegion` slice into `self.state`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Slice of owned `MlirRegion` handles.
    fn append_raw_regions(&mut self, raw: &[MlirRegion]) {
        if !raw.is_empty() {
            let count = isize::try_from(raw.len()).unwrap_or(isize::MAX);
            #[expect(
                unsafe_code,
                reason = "Transfers owned `MlirRegion`s into `MlirOperationState`."
            )]
            // SAFETY: Ownership of each `MlirRegion` in `raw` transfers to `self.state`.
            unsafe {
                mlirOperationStateAddOwnedRegions(&raw mut self.state, count, raw.as_ptr());
            }
        }
    }

    /// Appends CFG `successors` blocks to `self`.
    ///
    /// # Arguments
    ///
    /// * `successors` - Slice of borrowed destination [`Block`]s.
    #[must_use]
    pub fn add_successors(mut self, successors: &[&Block<'c>]) -> Self {
        if !successors.is_empty() {
            let raw: Vec<MlirBlock> = successors.iter().map(|b| b.to_raw()).collect();
            let count = isize::try_from(raw.len()).unwrap_or(isize::MAX);
            #[expect(
                unsafe_code,
                reason = "Appends successor blocks to `MlirOperationState`."
            )]
            // SAFETY: `raw` outlives `mlirOperationStateAddSuccessors`, which copies block pointers.
            unsafe {
                mlirOperationStateAddSuccessors(&raw mut self.state, count, raw.as_ptr());
            }
        }
        self
    }

    /// Enables `InferTypeOpInterface` result-type inference during [`Self::build`].
    #[must_use]
    pub fn enable_result_type_inference(mut self) -> Self {
        #[expect(
            unsafe_code,
            reason = "Enables result-type inference on `MlirOperationState`."
        )]
        // SAFETY: `self.state` is a valid initialized `MlirOperationState`.
        unsafe {
            mlirOperationStateEnableResultTypeInference(&raw mut self.state);
        }
        self
    }

    /// Finalizes `self` into an [`Operation`], returning an error if type inference fails.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `mlirOperationCreate` returns a null operation.
    pub fn build(mut self) -> Result<Operation<'c>> {
        #[expect(
            unsafe_code,
            reason = "Finalizes `MlirOperationState` via `mlirOperationCreate`."
        )]
        // SAFETY: `mlirOperationCreate` consumes the buffers owned by `self.state`.
        let raw = unsafe { mlirOperationCreate(&raw mut self.state) };
        if raw.ptr.is_null() {
            Err(CoblangError::MlirIrBuild {
                construct: coblang_common::MlirBuildConstruct::OperationBuilderBuild,
                message: String::from("`mlirOperationCreate` failed result-type inference"),
            })
        } else {
            #[expect(unsafe_code, reason = "Wraps non-null owned `MlirOperation`.")]
            // SAFETY: `raw.ptr` verified non-null above.
            Ok(unsafe { Operation::from_raw(raw) })
        }
    }

    /// Finalizes a fixed-schema dialect builder where explicit result types are provided (`infer == false`).
    #[must_use]
    pub(crate) fn build_fixed(mut self) -> Operation<'c> {
        #[expect(
            unsafe_code,
            reason = "Creates non-null fixed-schema dialect `MlirOperation`."
        )]
        // SAFETY: Fixed-schema dialect builders never set `enableResultTypeInference`, so
        // `mlirOperationCreate` unconditionally allocates a non-null `mlir::Operation*`.
        unsafe {
            Operation::from_raw(mlirOperationCreate(&raw mut self.state))
        }
    }
}

/// Reads operand `index` from `raw_op` after bounds validation.
///
/// # Arguments
///
/// * `raw_op` - Valid `MlirOperation`.
/// * `index` - Zero-based operand index.
///
/// # Errors
///
/// Returns [`CoblangError::MlirIrBuild`] if `index` is out of bounds.
fn raw_op_operand(raw_op: MlirOperation, index: usize) -> Result<MlirValue> {
    #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumOperands`.")]
    // SAFETY: `raw_op` is a valid `MlirOperation`.
    let count = usize::try_from(unsafe { mlirOperationGetNumOperands(raw_op) }).unwrap_or(0);
    if index >= count {
        return Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::OperationOperand,
            message: format!("operand index {index} out of bounds for count {count}"),
        });
    }
    let pos = isize::try_from(index).unwrap_or(0);
    #[expect(unsafe_code, reason = "Reads in-bounds operand `MlirValue`.")]
    // SAFETY: `index < count` verified above.
    Ok(unsafe { mlirOperationGetOperand(raw_op, pos) })
}

/// Reads result `index` from `raw_op` after bounds validation.
///
/// # Arguments
///
/// * `raw_op` - Valid `MlirOperation`.
/// * `index` - Zero-based result index.
///
/// # Errors
///
/// Returns [`CoblangError::MlirIrBuild`] if `index` is out of bounds.
fn raw_op_result(raw_op: MlirOperation, index: usize) -> Result<MlirValue> {
    #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumResults`.")]
    // SAFETY: `raw_op` is a valid `MlirOperation`.
    let count = usize::try_from(unsafe { mlirOperationGetNumResults(raw_op) }).unwrap_or(0);
    if index >= count {
        return Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::OperationResult,
            message: format!("result index {index} out of bounds for count {count}"),
        });
    }
    let pos = isize::try_from(index).unwrap_or(0);
    #[expect(unsafe_code, reason = "Reads in-bounds result `MlirValue`.")]
    // SAFETY: `index < count` verified above.
    Ok(unsafe { mlirOperationGetResult(raw_op, pos) })
}

/// Reads region `index` from `raw_op` after bounds validation.
///
/// # Arguments
///
/// * `raw_op` - Valid `MlirOperation`.
/// * `index` - Zero-based region index.
///
/// # Errors
///
/// Returns [`CoblangError::MlirIrBuild`] if `index` is out of bounds.
fn raw_op_region(raw_op: MlirOperation, index: usize) -> Result<MlirRegion> {
    #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumRegions`.")]
    // SAFETY: `raw_op` is a valid `MlirOperation`.
    let count = usize::try_from(unsafe { mlirOperationGetNumRegions(raw_op) }).unwrap_or(0);
    if index >= count {
        return Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::OperationRegion,
            message: format!("region index {index} out of bounds for count {count}"),
        });
    }
    let pos = isize::try_from(index).unwrap_or(0);
    #[expect(unsafe_code, reason = "Reads in-bounds `MlirRegion`.")]
    // SAFETY: `index < count` verified above.
    Ok(unsafe { mlirOperationGetRegion(raw_op, pos) })
}

/// Reads named attribute `name` from `raw_op`.
///
/// # Arguments
///
/// * `raw_op` - Valid `MlirOperation`.
/// * `name` - Attribute key name.
///
/// # Errors
///
/// Returns [`CoblangError::MlirIrBuild`] if `name` is missing.
fn raw_op_attribute<'c>(raw_op: MlirOperation, name: &str) -> Result<Attribute<'c>> {
    #[expect(unsafe_code, reason = "Reads `mlirOperationGetAttributeByName`.")]
    // SAFETY: `raw_op` is valid and `MlirStringRef::from_str(name)` outlives the call.
    let raw = unsafe { mlirOperationGetAttributeByName(raw_op, MlirStringRef::from_str(name)) };
    if raw.ptr.is_null() {
        Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::OperationAttribute,
            message: format!("missing attribute `{name}`"),
        })
    } else {
        #[expect(unsafe_code, reason = "Wraps non-null `MlirAttribute`.")]
        // SAFETY: `raw.ptr` verified non-null above.
        Ok(unsafe { Attribute::from_raw(raw) })
    }
}

/// Collects all `(Identifier, Attribute)` pairs on `raw_op`.
///
/// # Arguments
///
/// * `raw_op` - Valid `MlirOperation`.
fn raw_op_attributes<'c>(
    raw_op: MlirOperation,
) -> std::vec::IntoIter<(Identifier<'c>, Attribute<'c>)> {
    #[expect(unsafe_code, reason = "Reads `mlirOperationGetNumAttributes`.")]
    // SAFETY: `raw_op` is a valid `MlirOperation`.
    let count = unsafe { mlirOperationGetNumAttributes(raw_op) };
    let mut pairs = Vec::new();
    let mut idx: isize = 0;
    while idx < count {
        #[expect(unsafe_code, reason = "Reads in-bounds `MlirNamedAttribute`.")]
        // SAFETY: `0 <= idx < count` and `raw_op` belongs to `'c`.
        let pair = unsafe {
            let named = mlirOperationGetAttribute(raw_op, idx);
            (
                Identifier::from_raw(named.name),
                Attribute::from_raw(named.attribute),
            )
        };
        pairs.push(pair);
        idx += 1;
    }
    pairs.into_iter()
}
