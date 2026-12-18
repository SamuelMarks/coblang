//! Safe lifetime-branded MLIR `Region`, `RegionRef`, and `RegionLike` trait.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;

use crate::context::Context;
use crate::ir::block::{Block, BlockRef};
use crate::mlir_c::{
    MlirRegion, mlirRegionAppendOwnedBlock, mlirRegionCreate, mlirRegionDestroy,
    mlirRegionGetFirstBlock,
};

/// Shared operations across owned [`Region`] and borrowed [`RegionRef`] handles.
pub trait RegionLike<'c, 'a> {
    /// Returns the raw `MlirRegion` handle.
    #[must_use]
    fn to_raw(&self) -> MlirRegion;

    /// Returns the entry [`BlockRef`] of `self`, if non-empty.
    #[must_use]
    fn first_block(&self) -> Option<BlockRef<'c, 'a>> {
        #[expect(unsafe_code, reason = "Reads `mlirRegionGetFirstBlock`.")]
        // SAFETY: `self.to_raw()` is a valid `MlirRegion`.
        unsafe {
            BlockRef::from_option_raw(mlirRegionGetFirstBlock(self.to_raw()))
        }
    }

    /// Appends owned `block` to `self` and returns a borrowed [`BlockRef`].
    ///
    /// # Arguments
    ///
    /// * `block` - Owned [`Block`] transferred into `self`.
    fn append_block(&self, block: Block<'c>) -> BlockRef<'c, 'a> {
        let raw_blk = block.into_raw();
        #[expect(unsafe_code, reason = "Transfers owned `MlirBlock` into `MlirRegion`.")]
        // SAFETY: `self.to_raw()` is live and `raw_blk` is an unattached owned `MlirBlock`.
        unsafe {
            mlirRegionAppendOwnedBlock(self.to_raw(), raw_blk);
            BlockRef::from_raw(raw_blk)
        }
    }
}

/// Owned unattached MLIR region (`MlirRegion`).
#[repr(transparent)]
#[derive(Debug)]
pub struct Region<'c> {
    /// Underlying C `MlirRegion`.
    raw: MlirRegion,
    /// Ties `self` to `'c`.
    _context: PhantomData<&'c Context>,
}

impl Region<'_> {
    /// Allocates an empty owned [`Region`].
    #[must_use]
    pub fn new() -> Self {
        #[expect(unsafe_code, reason = "Allocates an owned `MlirRegion`.")]
        // SAFETY: `mlirRegionCreate` allocates a fresh unattached `MlirRegion`.
        let raw = unsafe { mlirRegionCreate() };
        Self {
            raw,
            _context: PhantomData,
        }
    }

    /// Consumes `self` and transfers ownership of the underlying `MlirRegion`.
    #[must_use]
    pub const fn into_raw(self) -> MlirRegion {
        let raw = self.raw;
        let _consumed = ManuallyDrop::new(self);
        raw
    }
}

impl Default for Region<'_> {
    /// Allocates an empty [`Region`].
    fn default() -> Self {
        Self::new()
    }
}

impl<'c: 'a, 'a> RegionLike<'c, 'a> for Region<'c> {
    /// Returns the raw `MlirRegion` handle.
    fn to_raw(&self) -> MlirRegion {
        self.raw
    }
}

impl Drop for Region<'_> {
    /// Releases the unattached `MlirRegion`.
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "Disposes unattached `MlirRegion` in `Drop`.")]
        // SAFETY: `self.raw` is an unattached owned `MlirRegion`.
        unsafe {
            mlirRegionDestroy(self.raw);
        }
    }
}

/// Borrowed reference to a [`Region`] attached to an [`Operation`](crate::ir::Operation).
#[repr(transparent)]
#[derive(Debug, Clone, Copy)]
pub struct RegionRef<'c, 'a> {
    /// Underlying C `MlirRegion`.
    raw: MlirRegion,
    /// Ties `self` to `'a` and `'c`.
    _reference: PhantomData<&'a Region<'c>>,
}

impl RegionRef<'_, '_> {
    /// Wraps a non-null `MlirRegion` valid for `'a`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Non-null `MlirRegion`.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid non-null `MlirRegion` attached to an operation live for `'a`.
    #[must_use]
    #[expect(unsafe_code, reason = "Wraps a borrowed non-null `MlirRegion`.")]
    pub const unsafe fn from_raw(raw: MlirRegion) -> Self {
        Self {
            raw,
            _reference: PhantomData,
        }
    }
}

impl<'c: 'a, 'a> RegionLike<'c, 'a> for RegionRef<'c, 'a> {
    /// Returns the raw `MlirRegion` handle.
    fn to_raw(&self) -> MlirRegion {
        self.raw
    }
}

impl<'c> Deref for RegionRef<'c, '_> {
    /// Dereferenced owned-view target type.
    type Target = Region<'c>;

    /// Borrows `self` as `&Region<'c>`.
    fn deref(&self) -> &Self::Target {
        #[expect(
            unsafe_code,
            reason = "Sound `#[repr(transparent)]` borrow of `RegionRef` as `&Region`."
        )]
        // SAFETY: Both `RegionRef<'c, '_>` and `Region<'c>` are `#[repr(transparent)]` around `MlirRegion`.
        unsafe {
            &*(&raw const self.raw).cast::<Region<'c>>()
        }
    }
}
