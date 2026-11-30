//! Pure-safe `scf` (Structured Control Flow) dialect operation builders (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationBuilder};
use crate::ir::region::Region;
use crate::ir::r#type::Type;
use crate::ir::value::Value;

/// Creates an `scf.for` counted loop operation.
///
/// # Arguments
///
/// * `start` - Inclusive lower bound (`index`).
/// * `end` - Exclusive upper bound (`index`).
/// * `step` - Positive step increment (`index`).
/// * `region` - Single-block loop body [`Region`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn r#for<'c>(
    start: Value<'c, '_>,
    end: Value<'c, '_>,
    step: Value<'c, '_>,
    region: Region<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("scf.for", location)
        .add_operands(&[start, end, step])
        .add_regions([region])
        .build_fixed()
}

/// Creates an `scf.if` structured conditional operation.
///
/// # Arguments
///
/// * `condition` - `i1` branch selector.
/// * `result_types` - Result [`Type`]s yielded by `then_region` and `else_region`.
/// * `then_region` - Single-block `then` [`Region`].
/// * `else_region` - Optional `else` [`Region`] (empty when one-sided).
/// * `location` - Source [`Location`].
#[must_use]
pub fn r#if<'c>(
    condition: Value<'c, '_>,
    result_types: &[Type<'c>],
    then_region: Region<'c>,
    else_region: Region<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("scf.if", location)
        .add_operands(&[condition])
        .add_results(result_types)
        .add_regions([then_region, else_region])
        .build_fixed()
}

/// Creates an `scf.yield` region terminator.
///
/// # Arguments
///
/// * `values` - Yielded SSA [`Value`]s.
/// * `location` - Source [`Location`].
#[must_use]
pub fn r#yield<'c>(values: &[Value<'c, '_>], location: Location<'c>) -> Operation<'c> {
    OperationBuilder::new("scf.yield", location)
        .add_operands(values)
        .build_fixed()
}
