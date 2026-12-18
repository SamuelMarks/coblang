//! Safe lifetime-branded MLIR `Block`, `BlockRef`, `BlockArgument`, and `BlockLike` trait.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;

use coblang_common::{CoblangError, Result};

use crate::context::Context;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationRef, OperationRefMut};
use crate::ir::r#type::Type;
use crate::ir::value::{Value, ValueLike};
use crate::mlir_c::{
    MlirBlock, MlirLocation, MlirType, MlirValue, mlirBlockAppendOwnedOperation, mlirBlockCreate,
    mlirBlockDestroy, mlirBlockEqual, mlirBlockGetArgument, mlirBlockGetFirstOperation,
    mlirBlockGetNextInRegion, mlirBlockGetNumArguments, mlirBlockGetParentRegion,
    mlirBlockInsertOwnedOperationAfter, mlirBlockInsertOwnedOperationBefore,
};

/// SSA block argument handle (`MlirValue`) tied to `'c` and parent block `'a`.
#[derive(Debug, Clone, Copy)]
pub struct BlockArgument<'c, 'a> {
    /// Underlying C `MlirValue`.
    raw: MlirValue,
    /// Ties `self` to `'c` and `'a`.
    _marker: PhantomData<(&'c Context, &'a ())>,
}

impl<'c> ValueLike<'c> for BlockArgument<'c, '_> {
    /// Returns the raw `MlirValue` handle.
    fn to_raw(&self) -> MlirValue {
        self.raw
    }
}

impl<'c, 'a> From<BlockArgument<'c, 'a>> for Value<'c, 'a> {
    /// Upcasts `arg` into a generic SSA [`Value`].
    ///
    /// # Arguments
    ///
    /// * `arg` - Source [`BlockArgument`].
    fn from(arg: BlockArgument<'c, 'a>) -> Self {
        #[expect(unsafe_code, reason = "Converts `BlockArgument` into `Value`.")]
        // SAFETY: `arg.raw` is a valid `MlirValue` for `'c` and `'a`.
        unsafe {
            Self::from_raw(arg.raw)
        }
    }
}

/// Shared operations across owned [`Block`] and borrowed [`BlockRef`] handles.
pub trait BlockLike<'c, 'a> {
    /// Returns the raw `MlirBlock` handle.
    #[must_use]
    fn to_raw(&self) -> MlirBlock;

    /// Returns the number of block arguments defined on `self`.
    #[must_use]
    fn argument_count(&self) -> usize {
        #[expect(unsafe_code, reason = "Queries `mlirBlockGetNumArguments`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirBlock`.
        let count = unsafe { mlirBlockGetNumArguments(self.to_raw()) };
        usize::try_from(count).unwrap_or(0)
    }

    /// Returns block argument `index`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based block argument index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.argument_count()`.
    fn argument(&self, index: usize) -> Result<BlockArgument<'c, 'a>> {
        let raw = raw_block_argument(self.to_raw(), index)?;
        Ok(BlockArgument {
            raw,
            _marker: PhantomData,
        })
    }

    /// Returns the first operation inside `self`, if non-empty.
    #[must_use]
    fn first_operation(&self) -> Option<OperationRef<'c, 'a>> {
        #[expect(unsafe_code, reason = "Reads `mlirBlockGetFirstOperation`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirBlock`.
        unsafe {
            OperationRef::from_option_raw(mlirBlockGetFirstOperation(self.to_raw()))
        }
    }

    /// Mutably borrows the first operation inside `self`, if non-empty.
    #[must_use]
    fn first_operation_mut(&self) -> Option<OperationRefMut<'c, 'a>> {
        #[expect(
            unsafe_code,
            reason = "Reads `mlirBlockGetFirstOperation` for mutable cursor."
        )]
        // SAFETY: `self.to_raw()` is a valid `MlirBlock`.
        unsafe {
            OperationRefMut::from_option_raw(mlirBlockGetFirstOperation(self.to_raw()))
        }
    }

    /// Returns the next sibling block in the enclosing region, if any.
    #[must_use]
    fn next_in_region(&self) -> Option<BlockRef<'c, 'a>> {
        let next_raw = raw_next_block_in_region(self.to_raw());
        #[expect(
            unsafe_code,
            reason = "Wraps nullable `MlirBlock` returned by `raw_next_block_in_region`."
        )]
        // SAFETY: `next_raw` is either null or a valid sibling `MlirBlock` in the same `'a` region.
        unsafe {
            BlockRef::from_option_raw(next_raw)
        }
    }

    /// Appends `operation` to the end of `self` and returns a borrowed [`OperationRef`].
    ///
    /// # Arguments
    ///
    /// * `operation` - Owned [`Operation`] transferred into `self`.
    fn append_operation(&self, operation: Operation<'c>) -> OperationRef<'c, 'a> {
        let raw_op = operation.into_raw();
        #[expect(
            unsafe_code,
            reason = "Transfers owned `MlirOperation` into `MlirBlock`."
        )]
        // SAFETY: `self.to_raw()` is live and `raw_op` is an unparented owned `MlirOperation`.
        unsafe {
            mlirBlockAppendOwnedOperation(self.to_raw(), raw_op);
            OperationRef::from_raw(raw_op)
        }
    }

    /// Inserts `operation` immediately after `one` in `self`.
    ///
    /// # Arguments
    ///
    /// * `one` - Anchor [`OperationRef`] inside `self`.
    /// * `operation` - Owned [`Operation`] transferred into `self`.
    fn insert_operation_after(
        &self,
        one: OperationRef<'c, 'a>,
        operation: Operation<'c>,
    ) -> OperationRef<'c, 'a> {
        let raw_op = operation.into_raw();
        #[expect(
            unsafe_code,
            reason = "Inserts owned `MlirOperation` after anchor in `MlirBlock`."
        )]
        // SAFETY: `one` belongs to `self` and `raw_op` is an unparented owned `MlirOperation`.
        unsafe {
            mlirBlockInsertOwnedOperationAfter(self.to_raw(), one.to_raw(), raw_op);
            OperationRef::from_raw(raw_op)
        }
    }

    /// Inserts `operation` immediately before `one` in `self`.
    ///
    /// # Arguments
    ///
    /// * `one` - Anchor [`OperationRef`] inside `self`.
    /// * `operation` - Owned [`Operation`] transferred into `self`.
    fn insert_operation_before(
        &self,
        one: OperationRef<'c, 'a>,
        operation: Operation<'c>,
    ) -> OperationRef<'c, 'a> {
        let raw_op = operation.into_raw();
        #[expect(
            unsafe_code,
            reason = "Inserts owned `MlirOperation` before anchor in `MlirBlock`."
        )]
        // SAFETY: `one` belongs to `self` and `raw_op` is an unparented owned `MlirOperation`.
        unsafe {
            mlirBlockInsertOwnedOperationBefore(self.to_raw(), one.to_raw(), raw_op);
            OperationRef::from_raw(raw_op)
        }
    }
}

/// Owned unattached MLIR basic block (`MlirBlock`).
#[repr(transparent)]
#[derive(Debug)]
pub struct Block<'c> {
    /// Underlying C `MlirBlock`.
    raw: MlirBlock,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl<'c> Block<'c> {
    /// Allocates a new owned [`Block`] with typed/located `arguments`.
    ///
    /// # Arguments
    ///
    /// * `arguments` - Slice of `(Type, Location)` pairs for the block's entry arguments.
    #[must_use]
    pub fn new(arguments: &[(Type<'c>, Location<'c>)]) -> Self {
        let raw_types: Vec<MlirType> = arguments.iter().map(|(ty, _)| ty.to_raw()).collect();
        let raw_locs: Vec<MlirLocation> = arguments.iter().map(|(_, loc)| loc.to_raw()).collect();
        let n_args = isize::try_from(arguments.len()).unwrap_or(isize::MAX);
        #[expect(unsafe_code, reason = "Allocates an owned `MlirBlock`.")]
        // SAFETY: `raw_types` and `raw_locs` have length `n_args` and outlive `mlirBlockCreate`.
        let raw = unsafe { mlirBlockCreate(n_args, raw_types.as_ptr(), raw_locs.as_ptr()) };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Consumes `self` and transfers ownership of the underlying `MlirBlock`.
    #[must_use]
    pub const fn into_raw(self) -> MlirBlock {
        let raw = self.raw;
        let _consumed = ManuallyDrop::new(self);
        raw
    }

    /// Returns the raw `MlirBlock` handle.
    #[must_use]
    pub const fn to_raw(&self) -> MlirBlock {
        self.raw
    }
}

impl<'c: 'a, 'a> BlockLike<'c, 'a> for Block<'c> {
    /// Returns the raw `MlirBlock` handle.
    fn to_raw(&self) -> MlirBlock {
        self.raw
    }
}

impl PartialEq for Block<'_> {
    /// Compares `self` and `other` via `mlirBlockEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`Block`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two `MlirBlock` handles.")]
        // SAFETY: Both `MlirBlock` handles are valid pointers.
        unsafe {
            mlirBlockEqual(self.raw, other.raw)
        }
    }
}

impl Eq for Block<'_> {}

impl Drop for Block<'_> {
    /// Releases the unattached `MlirBlock`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Disposes unattached `MlirBlock` in `Drop`.")]
        // SAFETY: `self.raw` is an unattached owned `MlirBlock`.
        unsafe {
            mlirBlockDestroy(self.raw);
        }
    }
}

/// Borrowed reference to a parented [`Block`] inside a `Region` or `Module`.
#[repr(transparent)]
#[derive(Debug, Clone, Copy)]
pub struct BlockRef<'c, 'a> {
    /// Underlying C `MlirBlock`.
    raw: MlirBlock,
    /// Ties `self` to `'a` and `'c`.
    _reference: PhantomData<&'a Block<'c>>,
}

impl<'c, 'a> BlockRef<'c, 'a> {
    /// Wraps a non-null `MlirBlock` valid for `'a`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirBlock`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirBlock` parented in an object live for `'a`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps a borrowed non-null `MlirBlock`.")]
    pub const unsafe fn from_raw(raw: MlirBlock) -> Self {
        Self {
            raw,
            _reference: PhantomData,
        }
    }

    /// Wraps a possibly-null `MlirBlock` into `Option<BlockRef>`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `MlirBlock` (null when absent).
    ///
    /// # Safety
    ///
    /// If non-null, `raw` must be valid for `'a`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Converts nullable `MlirBlock` into `Option<BlockRef>`."
    )]
    pub const unsafe fn from_option_raw(raw: MlirBlock) -> Option<Self> {
        if raw.ptr.is_null() {
            None
        } else {
            Some(Self {
                raw,
                _reference: PhantomData,
            })
        }
    }

    /// Returns block argument `index` preserving lifetime `'a`.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based block argument index.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::MlirIrBuild`] if `index >= self.argument_count()`.
    pub fn argument(self, index: usize) -> Result<BlockArgument<'c, 'a>> {
        <Self as BlockLike<'c, 'a>>::argument(&self, index)
    }
}

impl<'c: 'a, 'a> BlockLike<'c, 'a> for BlockRef<'c, 'a> {
    /// Returns the raw `MlirBlock` handle.
    fn to_raw(&self) -> MlirBlock {
        self.raw
    }
}

impl<'c> Deref for BlockRef<'c, '_> {
    /// Dereferenced owned-view target type.
    type Target = Block<'c>;

    /// Borrows `self` as `&Block<'c>`.
    fn deref(&self) -> &Self::Target {
        #[expect(
            unsafe_code,
            reason = "Sound `#[repr(transparent)]` borrow of `BlockRef` as `&Block`."
        )]
        // SAFETY: Both `BlockRef<'c, '_>` and `Block<'c>` are `#[repr(transparent)]` around `MlirBlock`.
        unsafe {
            &*(&raw const self.raw).cast::<Block<'c>>()
        }
    }
}

impl PartialEq for BlockRef<'_, '_> {
    /// Compares `self` and `other` via `mlirBlockEqual`.
    ///
    /// # Arguments
    ///
    /// * `other` - Right-hand [`BlockRef`].
    fn eq(&self, other: &Self) -> bool {
        #[expect(unsafe_code, reason = "Compares two borrowed `MlirBlock` handles.")]
        // SAFETY: Both `MlirBlock` handles are valid pointers.
        unsafe {
            mlirBlockEqual(self.raw, other.raw)
        }
    }
}

impl Eq for BlockRef<'_, '_> {}

/// Returns the next sibling `MlirBlock` in `raw_blk`'s parent region, or a null `MlirBlock` when
/// `raw_blk` is unattached or is the final block in its region.
///
/// Checking `mlirBlockGetParentRegion` first avoids C++ undefined behavior inside MLIR's
/// `llvm::ilist_node_with_parent<mlir::Block, mlir::Region>::getNextNode()` when `getParent()` is null.
///
/// # Arguments
///
/// * `raw_blk` - Valid `MlirBlock` handle.
fn raw_next_block_in_region(raw_blk: MlirBlock) -> MlirBlock {
    #[expect(
        unsafe_code,
        reason = "Queries `mlirBlockGetParentRegion` before `mlirBlockGetNextInRegion`."
    )]
    // SAFETY: `raw_blk` is a valid `MlirBlock`; `mlirBlockGetParentRegion` returns null when unattached.
    unsafe {
        if mlirBlockGetParentRegion(raw_blk).ptr.is_null() {
            MlirBlock {
                ptr: std::ptr::null_mut(),
            }
        } else {
            mlirBlockGetNextInRegion(raw_blk)
        }
    }
}

/// Reads block argument `index` from `raw_blk` after bounds validation.
///
/// # Arguments
///
/// * `raw_blk` - Valid `MlirBlock`.
/// * `index` - Zero-based block argument index.
///
/// # Errors
///
/// Returns [`CoblangError::MlirIrBuild`] if `index` is out of bounds.
fn raw_block_argument(raw_blk: MlirBlock, index: usize) -> Result<MlirValue> {
    #[expect(unsafe_code, reason = "Queries `mlirBlockGetNumArguments`.")]
    // SAFETY: `raw_blk` is a valid `MlirBlock` passed from `BlockLike`.
    let count = usize::try_from(unsafe { mlirBlockGetNumArguments(raw_blk) }).unwrap_or(0);
    if index >= count {
        return Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::BlockArgument,
            message: format!("block argument index {index} out of bounds for count {count}"),
        });
    }
    let pos = isize::try_from(index).unwrap_or(0);
    #[expect(unsafe_code, reason = "Reads in-bounds `MlirValue` block argument.")]
    // SAFETY: `index < count` verified above.
    Ok(unsafe { mlirBlockGetArgument(raw_blk, pos) })
}
