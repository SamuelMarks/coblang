//! Pure-safe `cf` (ControlFlow) dialect operation builders (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use coblang_common::{CoblangError, Result};

use crate::context::Context;
use crate::ir::attribute::{
    Attribute, DenseElementsAttribute, DenseI32ArrayAttribute, IntegerAttribute,
};
use crate::ir::block::{Block, BlockLike};
use crate::ir::identifier::Identifier;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationBuilder};
use crate::ir::r#type::{RankedTensorType, Type};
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

/// Creates a multi-way `cf.switch` branch terminator (`br_table` on WebAssembly).
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `case_values` - Integer case constants matching `destinations` 1-to-1.
/// * `flag` - Integer selector operand.
/// * `flag_type` - Integer [`Type`] of `flag`.
/// * `default_destination` - `(default_block, default_operands)` fallback target.
/// * `destinations` - Per-case `(case_block, case_operands)` targets.
/// * `location` - Source [`Location`].
///
/// # Errors
///
/// Returns [`CoblangError::MlirIrBuild`] if `case_values.len() != destinations.len()`
/// or dense case-value tensor construction fails.
pub fn switch<'c>(
    context: &'c Context,
    case_values: &[i64],
    flag: Value<'c, '_>,
    flag_type: Type<'c>,
    default_destination: (&Block<'c>, &[Value<'c, '_>]),
    destinations: &[(&Block<'c>, &[Value<'c, '_>])],
    location: Location<'c>,
) -> Result<Operation<'c>> {
    if case_values.len() != destinations.len() {
        return Err(CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::CfSwitch,
            message: format!(
                "case_values count ({}) does not match destinations count ({})",
                case_values.len(),
                destinations.len()
            ),
        });
    }
    let (default_block, default_operands) = default_destination;
    let n_default = i32::try_from(default_operands.len()).unwrap_or(i32::MAX);
    let mut case_operand_segments = Vec::with_capacity(destinations.len());
    let mut total_case_operands = 0_usize;
    for &(_, ops) in destinations {
        total_case_operands = total_case_operands.saturating_add(ops.len());
        case_operand_segments.push(i32::try_from(ops.len()).unwrap_or(i32::MAX));
    }
    let n_cases_total = i32::try_from(total_case_operands).unwrap_or(i32::MAX);

    let mut all_operands = Vec::with_capacity(1 + default_operands.len() + total_case_operands);
    all_operands.push(flag);
    all_operands.extend_from_slice(default_operands);
    for &(_, ops) in destinations {
        all_operands.extend_from_slice(ops);
    }

    let mut all_successors = Vec::with_capacity(1 + destinations.len());
    all_successors.push(default_block);
    for &(blk, _) in destinations {
        all_successors.push(blk);
    }

    let mut attrs = vec![
        (
            Identifier::new(context, "operandSegmentSizes"),
            DenseI32ArrayAttribute::new(context, &[1, n_default, n_cases_total]).into(),
        ),
        (
            Identifier::new(context, "case_operand_segments"),
            DenseI32ArrayAttribute::new(context, &case_operand_segments).into(),
        ),
    ];
    if !case_values.is_empty() {
        let elem_attrs: Vec<Attribute<'c>> = case_values
            .iter()
            .map(|&v| IntegerAttribute::new(flag_type, v).into())
            .collect();
        let len_u64 = u64::try_from(case_values.len()).unwrap_or(0);
        let tensor_ty = RankedTensorType::new(&[len_u64], flag_type, None);
        let case_vals_attr = DenseElementsAttribute::from_ranked_tensor(tensor_ty, &elem_attrs);
        attrs.push((
            Identifier::new(context, "case_values"),
            case_vals_attr.into(),
        ));
    }

    Ok(OperationBuilder::new("cf.switch", location)
        .add_attributes(&attrs)
        .add_operands(&all_operands)
        .add_successors(&all_successors)
        .build_fixed())
}
