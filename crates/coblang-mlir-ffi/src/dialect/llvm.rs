//! Audited `llvm` dialect types, attributes, options, and operation builders.

use crate::context::Context;
use crate::ir::attribute::{Attribute, DenseI32ArrayAttribute, IntegerAttribute, TypeAttribute};
use crate::ir::identifier::Identifier;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationBuilder};
use crate::ir::r#type::Type;
use crate::ir::value::{Value, ValueLike};

/// `llvm` dialect type constructors (`!llvm.ptr`, `!llvm.array<N x T>`).
pub mod r#type {
    use core::ffi::c_uint;

    use crate::context::Context;
    use crate::ir::r#type::Type;
    use crate::mlir_c::{mlirLLVMArrayTypeGet, mlirLLVMPointerTypeGet};

    /// Creates an opaque `!llvm.ptr` type in `address_space`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    /// * `address_space` - Address space (`0` for default flat memory).
    #[must_use]
    pub fn pointer(context: &Context, address_space: c_uint) -> Type<'_> {
        #[expect(
            unsafe_code,
            reason = "Creates `!llvm.ptr` via `mlirLLVMPointerTypeGet`."
        )]
        // SAFETY: `context.to_raw()` is live.
        unsafe {
            Type::from_raw(mlirLLVMPointerTypeGet(context.to_raw(), address_space))
        }
    }

    /// Creates an `!llvm.array<size x ty>` aggregate type.
    ///
    /// # Arguments
    ///
    /// * `ty` - Element [`Type`].
    /// * `size` - Fixed element count.
    #[must_use]
    pub fn array(ty: Type<'_>, size: c_uint) -> Type<'_> {
        #[expect(
            unsafe_code,
            reason = "Creates `!llvm.array` via `mlirLLVMArrayTypeGet`."
        )]
        // SAFETY: `ty.to_raw()` is a valid `MlirType` in `'c`.
        unsafe {
            Type::from_raw(mlirLLVMArrayTypeGet(ty.to_raw(), size))
        }
    }
}

/// `llvm` dialect `#llvm.linkage<...>` attribute constructors.
pub mod attributes {
    #![forbid(unsafe_code)]

    use crate::context::Context;
    use crate::ir::attribute::Attribute;

    /// Supported `#llvm.linkage<...>` enumerants.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Linkage {
        /// Module-private internal linkage (`#llvm.linkage<internal>`).
        Internal,
        /// Externally visible linkage (`#llvm.linkage<external>`).
        External,
    }

    /// Constructs the `#llvm.linkage<...>` [`Attribute`] for `linkage_kind`.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`] with the `llvm` dialect loaded.
    /// * `linkage_kind` - Desired [`Linkage`].
    #[must_use]
    pub fn linkage(context: &Context, linkage_kind: Linkage) -> Attribute<'_> {
        let literal = match linkage_kind {
            Linkage::Internal => c"#llvm.linkage<internal>",
            Linkage::External => c"#llvm.linkage<external>",
        };
        Attribute::parse_static_literal(context, literal)
    }
}

/// Optional attributes attached to `llvm.alloca`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllocaOptions<'c> {
    /// Optional alignment attribute (`i64`).
    align: Option<IntegerAttribute<'c>>,
    /// Optional pointee element type for opaque pointers.
    elem_type: Option<TypeAttribute<'c>>,
}

impl<'c> AllocaOptions<'c> {
    /// Creates default [`AllocaOptions`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            align: None,
            elem_type: None,
        }
    }

    /// Sets the byte alignment on `llvm.alloca`.
    ///
    /// # Arguments
    ///
    /// * `align` - Optional `i64` [`IntegerAttribute`] alignment.
    #[must_use]
    pub const fn align(mut self, align: Option<IntegerAttribute<'c>>) -> Self {
        self.align = align;
        self
    }

    /// Sets the pointee `elem_type` attribute required by opaque-pointer `llvm.alloca`.
    ///
    /// # Arguments
    ///
    /// * `elem_type` - Optional [`TypeAttribute`] describing allocated element layout.
    #[must_use]
    pub const fn elem_type(mut self, elem_type: Option<TypeAttribute<'c>>) -> Self {
        self.elem_type = elem_type;
        self
    }

    /// Materializes configured options into `(Identifier, Attribute)` pairs.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    fn into_attributes(self, context: &'c Context) -> Vec<(Identifier<'c>, Attribute<'c>)> {
        let mut out = Vec::new();
        if let Some(align) = self.align {
            out.push((Identifier::new(context, "alignment"), align.into()));
        }
        if let Some(elem_type) = self.elem_type {
            out.push((Identifier::new(context, "elem_type"), elem_type.into()));
        }
        out
    }
}

/// Optional alignment attributes attached to `llvm.load` and `llvm.store`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoadStoreOptions<'c> {
    /// Optional alignment attribute (`i64`).
    align: Option<IntegerAttribute<'c>>,
}

impl<'c> LoadStoreOptions<'c> {
    /// Creates default [`LoadStoreOptions`].
    #[must_use]
    pub const fn new() -> Self {
        Self { align: None }
    }

    /// Sets the byte alignment on `llvm.load` or `llvm.store`.
    ///
    /// # Arguments
    ///
    /// * `align` - Optional `i64` [`IntegerAttribute`] alignment.
    #[must_use]
    pub const fn align(mut self, align: Option<IntegerAttribute<'c>>) -> Self {
        self.align = align;
        self
    }

    /// Materializes configured options into `(Identifier, Attribute)` pairs.
    ///
    /// # Arguments
    ///
    /// * `context` - Owning [`Context`].
    fn into_attributes(self, context: &'c Context) -> Vec<(Identifier<'c>, Attribute<'c>)> {
        let mut out = Vec::new();
        if let Some(align) = self.align {
            out.push((Identifier::new(context, "alignment"), align.into()));
        }
        out
    }
}

/// Creates an `llvm.alloca` stack allocation operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `array_size` - Element count SSA [`Value`].
/// * `ptr_type` - Result `!llvm.ptr` [`Type`].
/// * `location` - Source [`Location`].
/// * `extra_options` - [`AllocaOptions`] (`elem_type`, `alignment`).
#[must_use]
pub fn alloca<'c>(
    context: &'c Context,
    array_size: Value<'c, '_>,
    ptr_type: Type<'c>,
    location: Location<'c>,
    extra_options: AllocaOptions<'c>,
) -> Operation<'c> {
    let attrs = extra_options.into_attributes(context);
    OperationBuilder::new("llvm.alloca", location)
        .add_operands(&[array_size])
        .add_attributes(&attrs)
        .add_results(&[ptr_type])
        .build_fixed()
}

/// Creates an `llvm.load` memory read operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `addr` - Source `!llvm.ptr` [`Value`].
/// * `r#type` - Loaded value [`Type`].
/// * `location` - Source [`Location`].
/// * `extra_options` - [`LoadStoreOptions`] (`alignment`).
#[must_use]
pub fn load<'c>(
    context: &'c Context,
    addr: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
    extra_options: LoadStoreOptions<'c>,
) -> Operation<'c> {
    let attrs = extra_options.into_attributes(context);
    OperationBuilder::new("llvm.load", location)
        .add_operands(&[addr])
        .add_attributes(&attrs)
        .add_results(&[r#type])
        .build_fixed()
}

/// Creates an `llvm.store` memory write operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `value` - Value [`Value`] to store.
/// * `addr` - Destination `!llvm.ptr` [`Value`].
/// * `location` - Source [`Location`].
/// * `extra_options` - [`LoadStoreOptions`] (`alignment`).
#[must_use]
pub fn store<'c>(
    context: &'c Context,
    value: Value<'c, '_>,
    addr: Value<'c, '_>,
    location: Location<'c>,
    extra_options: LoadStoreOptions<'c>,
) -> Operation<'c> {
    let attrs = extra_options.into_attributes(context);
    OperationBuilder::new("llvm.store", location)
        .add_operands(&[value, addr])
        .add_attributes(&attrs)
        .build_fixed()
}

/// Creates a constant-index `llvm.getelementptr` operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `ptr` - Base `!llvm.ptr` [`Value`].
/// * `indices` - Constant `i32` [`DenseI32ArrayAttribute`] indices.
/// * `element_type` - Pointee [`Type`].
/// * `result_type` - Result `!llvm.ptr` [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn get_element_ptr<'c>(
    context: &'c Context,
    ptr: Value<'c, '_>,
    indices: DenseI32ArrayAttribute<'c>,
    element_type: Type<'c>,
    result_type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("llvm.getelementptr", location)
        .add_attributes(&[
            (
                Identifier::new(context, "rawConstantIndices"),
                indices.into(),
            ),
            (
                Identifier::new(context, "elem_type"),
                TypeAttribute::new(element_type).into(),
            ),
        ])
        .add_operands(&[ptr])
        .add_results(&[result_type])
        .build_fixed()
}

/// Creates a dynamic-index `llvm.getelementptr` operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `ptr` - Base `!llvm.ptr` [`Value`].
/// * `indices` - Dynamic SSA index [`Value`] array.
/// * `element_type` - Pointee [`Type`].
/// * `result_type` - Result `!llvm.ptr` [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn get_element_ptr_dynamic<'c, const N: usize>(
    context: &'c Context,
    ptr: Value<'c, '_>,
    indices: &[Value<'c, '_>; N],
    element_type: Type<'c>,
    result_type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("llvm.getelementptr", location)
        .add_attributes(&[
            (
                Identifier::new(context, "rawConstantIndices"),
                DenseI32ArrayAttribute::new(context, &[i32::MIN; N]).into(),
            ),
            (
                Identifier::new(context, "elem_type"),
                TypeAttribute::new(element_type).into(),
            ),
        ])
        .add_operands(&[ptr])
        .add_operands(indices)
        .add_results(&[result_type])
        .build_fixed()
}

/// Creates an `llvm.intr.bswap` byte-swap intrinsic operation.
///
/// # Arguments
///
/// * `value` - Integer operand.
/// * `r#type` - Result integer [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn intr_bswap<'c>(
    value: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    let _ignored = value.r#type();
    OperationBuilder::new("llvm.intr.bswap", location)
        .add_operands(&[value])
        .add_results(&[r#type])
        .build_fixed()
}

/// Creates an `llvm.mlir.zero` aggregate/pointer zero-value operation.
///
/// # Arguments
///
/// * `r#type` - Zeroed [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn zero<'c>(r#type: Type<'c>, location: Location<'c>) -> Operation<'c> {
    OperationBuilder::new("llvm.mlir.zero", location)
        .add_results(&[r#type])
        .build_fixed()
}

/// Creates an `llvm.unreachable` terminator operation.
///
/// # Arguments
///
/// * `location` - Source [`Location`].
#[must_use]
pub fn unreachable(location: Location<'_>) -> Operation<'_> {
    OperationBuilder::new("llvm.unreachable", location).build_fixed()
}

/// Creates an `llvm.return` terminator with an optional return value.
///
/// # Arguments
///
/// * `value` - Optional returned SSA [`Value`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn r#return<'c>(value: Option<Value<'c, '_>>, location: Location<'c>) -> Operation<'c> {
    let builder = OperationBuilder::new("llvm.return", location);
    if let Some(val) = value {
        builder.add_operands(&[val]).build_fixed()
    } else {
        builder.build_fixed()
    }
}
