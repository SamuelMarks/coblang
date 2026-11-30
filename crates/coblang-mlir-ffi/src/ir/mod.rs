//! Safe MLIR intermediate representation (`Location`, `Module`, `Region`, `Block`, `Operation`, `Type`, `Attribute`, `Value`).

/// Interned `Attribute` and typed attribute wrappers.
pub mod attribute;
/// Basic `Block`, `BlockRef`, `BlockArgument`, and `BlockLike`.
pub mod block;
/// Interned `Identifier` wrapper.
pub mod identifier;
/// Source `Location` wrapper.
pub mod location;
/// Top-level `Module` wrapper.
pub mod module;
/// `Operation`, `OperationRef`, `OperationRefMut`, `OperationResult`, and `OperationBuilder`.
pub mod operation;
/// Nested `Region`, `RegionRef`, and `RegionLike`.
pub mod region;
/// Interned `Type`, `IntegerType`, `FunctionType`, and `RankedTensorType`.
pub mod r#type;
/// SSA `Value` and `ValueLike`.
pub mod value;

pub use attribute::Attribute;
pub use block::{Block, BlockLike, BlockRef};
pub use identifier::Identifier;
pub use location::Location;
pub use module::Module;
pub use operation::{Operation, OperationLike, OperationMutLike, OperationRef, OperationRefMut};
pub use region::{Region, RegionLike, RegionRef};
pub use r#type::Type;
pub use value::{Value, ValueLike};
