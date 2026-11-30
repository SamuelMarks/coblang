//! Pure-safe `cf` (ControlFlow) dialect operation builders (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use crate::context::Context;
use crate::ir::attribute::DenseI32ArrayAttribute;
use crate::ir::block::{Block, BlockLike};
use crate::ir::identifier::Identifier;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationBuilder};
use crate::ir::value::Value;

/// Creates an unconditional `cf.br` branch terminator.
///
/// # Arguments
///
/// * `successor` - Target [`Block`].
/// * `destination_operands` - Block arguments forwarded to `successor`.
/// * `location` - Source [`Location`].
#[must_use]
pub fn br<'c>(
    successor: &Block<'c>,
    destination_operands: &[Value<'c, '_>],
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("cf.br", location)
        .add_operands(destination_operands)
        .add_successors(&[successor])
        .build_fixed()
}

/// Creates a conditional `cf.cond_br` branch terminator.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `condition` - `i1` branch condition operand.
/// * `true_successor` - Target [`Block`] when `condition == 1`.
/// * `false_successor` - Target [`Block`] when `condition == 0`.
/// * `true_successor_operands` - Arguments forwarded to `true_successor`.
/// * `false_successor_operands` - Arguments forwarded to `false_successor`.
/// * `location` - Source [`Location`].
#[must_use]
pub fn cond_br<'c>(
    context: &'c Context,
    condition: Value<'c, '_>,
    true_successor: &Block<'c>,
    false_successor: &Block<'c>,
    true_successor_operands: &[Value<'c, '_>],
    false_successor_operands: &[Value<'c, '_>],
    location: Location<'c>,
) -> Operation<'c> {
    let n_true = i32::try_from(true_successor.argument_count()).unwrap_or(i32::MAX);
    let n_false = i32::try_from(false_successor.argument_count()).unwrap_or(i32::MAX);
    let mut all_operands =
        Vec::with_capacity(1 + true_successor_operands.len() + false_successor_operands.len());
    all_operands.push(condition);
    all_operands.extend_from_slice(true_successor_operands);
    all_operands.extend_from_slice(false_successor_operands);

    OperationBuilder::new("cf.cond_br", location)
        .add_attributes(&[(
            Identifier::new(context, "operand_segment_sizes"),
            DenseI32ArrayAttribute::new(context, &[1, n_true, n_false]).into(),
        )])
        .add_operands(&all_operands)
        .add_successors(&[true_successor, false_successor])
        .build_fixed()
}
