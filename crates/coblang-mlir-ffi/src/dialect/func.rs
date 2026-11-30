//! Pure-safe `func` dialect operation builders (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use crate::context::Context;
use crate::ir::attribute::{Attribute, FlatSymbolRefAttribute, StringAttribute, TypeAttribute};
use crate::ir::identifier::Identifier;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationBuilder};
use crate::ir::region::Region;
use crate::ir::r#type::{FunctionType, Type};
use crate::ir::value::Value;

/// Creates a direct `func.call` operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `function` - Callee [`FlatSymbolRefAttribute`].
/// * `arguments` - Call argument [`Value`]s.
/// * `result_types` - Expected result [`Type`]s.
/// * `location` - Source [`Location`].
#[must_use]
pub fn call<'c>(
    context: &'c Context,
    function: FlatSymbolRefAttribute<'c>,
    arguments: &[Value<'c, '_>],
    result_types: &[Type<'c>],
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("func.call", location)
        .add_attributes(&[(Identifier::new(context, "callee"), function.into())])
        .add_operands(arguments)
        .add_results(result_types)
        .build_fixed()
}

/// Creates a `func.constant` symbol-address materialization operation.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `function` - Referenced [`FlatSymbolRefAttribute`].
/// * `r#type` - Target [`FunctionType`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn constant<'c>(
    context: &'c Context,
    function: FlatSymbolRefAttribute<'c>,
    r#type: FunctionType<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("func.constant", location)
        .add_attributes(&[(Identifier::new(context, "value"), function.into())])
        .add_results(&[r#type.into()])
        .build_fixed()
}

/// Creates a `func.func` function definition or external declaration.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `name` - Symbol name [`StringAttribute`].
/// * `r#type` - Function signature [`TypeAttribute`].
/// * `region` - Function body [`Region`] (empty for declarations).
/// * `attributes` - Additional named attributes (e.g. `sym_visibility`).
/// * `location` - Source [`Location`].
#[must_use]
pub fn func<'c>(
    context: &'c Context,
    name: StringAttribute<'c>,
    r#type: TypeAttribute<'c>,
    region: Region<'c>,
    attributes: &[(Identifier<'c>, Attribute<'c>)],
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("func.func", location)
        .add_attributes(&[
            (Identifier::new(context, "sym_name"), name.into()),
            (Identifier::new(context, "function_type"), r#type.into()),
        ])
        .add_attributes(attributes)
        .add_regions([region])
        .build_fixed()
}

/// Creates a `func.return` terminator.
///
/// # Arguments
///
/// * `operands` - Returned SSA [`Value`]s.
/// * `location` - Source [`Location`].
#[must_use]
pub fn r#return<'c>(operands: &[Value<'c, '_>], location: Location<'c>) -> Operation<'c> {
    OperationBuilder::new("func.return", location)
        .add_operands(operands)
        .build_fixed()
}
