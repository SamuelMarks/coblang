//! Pure-safe `arith` dialect operation builders (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use crate::context::Context;
use crate::ir::attribute::{Attribute, IntegerAttribute};
use crate::ir::identifier::Identifier;
use crate::ir::location::Location;
use crate::ir::operation::{Operation, OperationBuilder};
use crate::ir::r#type::{IntegerType, Type};
use crate::ir::value::{Value, ValueLike};

/// Integer comparison predicates for `arith.cmpi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CmpiPredicate {
    /// Equal (`==`, `0`).
    Eq = 0,
    /// Not equal (`!=`, `1`).
    Ne = 1,
    /// Signed less than (`<`, `2`).
    Slt = 2,
    /// Signed less than or equal (`<=`, `3`).
    Sle = 3,
    /// Signed greater than (`>`, `4`).
    Sgt = 4,
    /// Signed greater than or equal (`>=`, `5`).
    Sge = 5,
    /// Unsigned less than (`ult`, `6`).
    Ult = 6,
    /// Unsigned less than or equal (`ule`, `7`).
    Ule = 7,
    /// Unsigned greater than (`ugt`, `8`).
    Ugt = 8,
    /// Unsigned greater than or equal (`uge`, `9`).
    Uge = 9,
}

impl CmpiPredicate {
    /// Returns the MLIR `i64` discriminant of `self`.
    #[must_use]
    pub const fn code(self) -> i64 {
        self as i64
    }
}

/// Builds a same-type binary `arith.*` operation (`lhs`, `rhs` -> `lhs.type()`).
///
/// # Arguments
///
/// * `op_name` - Full dialect operation name (e.g. `"arith.addi"`).
/// * `lhs` - Left-hand SSA operand.
/// * `rhs` - Right-hand SSA operand.
/// * `location` - Source [`Location`].
fn binary_op<'c>(
    op_name: &str,
    lhs: Value<'c, '_>,
    rhs: Value<'c, '_>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new(op_name, location)
        .add_operands(&[lhs, rhs])
        .add_results(&[lhs.r#type()])
        .build_fixed()
}

/// Builds a unary cast `arith.*` operation (`operand` -> `result_type`).
///
/// # Arguments
///
/// * `op_name` - Full dialect operation name (e.g. `"arith.extsi"`).
/// * `operand` - Input SSA operand.
/// * `result_type` - Target [`Type`].
/// * `location` - Source [`Location`].
fn cast_op<'c>(
    op_name: &str,
    operand: Value<'c, '_>,
    result_type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new(op_name, location)
        .add_operands(&[operand])
        .add_results(&[result_type])
        .build_fixed()
}

/// Creates an `arith.constant` operation producing `value.type()`.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `value` - Typed constant [`Attribute`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn constant<'c>(
    context: &'c Context,
    value: Attribute<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    let result_ty = value.r#type();
    OperationBuilder::new("arith.constant", location)
        .add_attributes(&[(Identifier::new(context, "value"), value)])
        .add_results(&[result_ty])
        .build_fixed()
}

/// Creates an `arith.cmpi` operation returning `i1`.
///
/// # Arguments
///
/// * `context` - Owning [`Context`].
/// * `predicate` - Integer comparison [`CmpiPredicate`].
/// * `lhs` - Left-hand integer operand.
/// * `rhs` - Right-hand integer operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn cmpi<'c>(
    context: &'c Context,
    predicate: CmpiPredicate,
    lhs: Value<'c, '_>,
    rhs: Value<'c, '_>,
    location: Location<'c>,
) -> Operation<'c> {
    let i64_ty: Type<'c> = IntegerType::new(context, 64).into();
    let i1_ty: Type<'c> = IntegerType::new(context, 1).into();
    let lhs_ty_str = lhs.r#type().to_string();
    let res_ty = lhs_ty_str
        .strip_prefix("vector<")
        .and_then(|s| s.rsplit_once('x'))
        .and_then(|(dims, _)| Type::parse(context, &format!("vector<{dims}xi1>")))
        .unwrap_or(i1_ty);
    OperationBuilder::new("arith.cmpi", location)
        .add_attributes(&[(
            Identifier::new(context, "predicate"),
            IntegerAttribute::new(i64_ty, predicate.code()).into(),
        )])
        .add_operands(&[lhs, rhs])
        .add_results(&[res_ty])
        .build_fixed()
}

/// Creates an `arith.select` ternary mux operation.
///
/// # Arguments
///
/// * `condition` - `i1` selector operand.
/// * `true_value` - Value chosen when `condition == 1`.
/// * `false_value` - Value chosen when `condition == 0`.
/// * `location` - Source [`Location`].
#[must_use]
pub fn select<'c>(
    condition: Value<'c, '_>,
    true_value: Value<'c, '_>,
    false_value: Value<'c, '_>,
    location: Location<'c>,
) -> Operation<'c> {
    OperationBuilder::new("arith.select", location)
        .add_operands(&[condition, true_value, false_value])
        .add_results(&[true_value.r#type()])
        .build_fixed()
}

/// Creates an `arith.addi` operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand integer operand.
/// * `rhs` - Right-hand integer operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn addi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.addi", lhs, rhs, location)
}

/// Creates an `arith.subi` operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand integer operand.
/// * `rhs` - Right-hand integer operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn subi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.subi", lhs, rhs, location)
}

/// Creates an `arith.muli` operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand integer operand.
/// * `rhs` - Right-hand integer operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn muli<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.muli", lhs, rhs, location)
}

/// Creates an `arith.divsi` signed integer division operation.
///
/// # Arguments
///
/// * `lhs` - Dividend operand.
/// * `rhs` - Divisor operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn divsi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.divsi", lhs, rhs, location)
}

/// Creates an `arith.divui` unsigned integer division operation.
///
/// # Arguments
///
/// * `lhs` - Dividend operand.
/// * `rhs` - Divisor operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn divui<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.divui", lhs, rhs, location)
}

/// Creates an `arith.remsi` signed integer remainder operation.
///
/// # Arguments
///
/// * `lhs` - Dividend operand.
/// * `rhs` - Divisor operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn remsi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.remsi", lhs, rhs, location)
}

/// Creates an `arith.remui` unsigned integer remainder operation.
///
/// # Arguments
///
/// * `lhs` - Dividend operand.
/// * `rhs` - Divisor operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn remui<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.remui", lhs, rhs, location)
}

/// Creates an `arith.andi` bitwise AND operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand.
/// * `rhs` - Right-hand operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn andi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.andi", lhs, rhs, location)
}

/// Creates an `arith.ori` bitwise OR operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand.
/// * `rhs` - Right-hand operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn ori<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.ori", lhs, rhs, location)
}

/// Creates an `arith.xori` bitwise XOR operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand.
/// * `rhs` - Right-hand operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn xori<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.xori", lhs, rhs, location)
}

/// Creates an `arith.shli` shift-left operation.
///
/// # Arguments
///
/// * `lhs` - Value operand.
/// * `rhs` - Shift-amount operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn shli<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.shli", lhs, rhs, location)
}

/// Creates an `arith.shrui` logical shift-right operation.
///
/// # Arguments
///
/// * `lhs` - Value operand.
/// * `rhs` - Shift-amount operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn shrui<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.shrui", lhs, rhs, location)
}

/// Creates an `arith.maxsi` signed maximum operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand.
/// * `rhs` - Right-hand operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn maxsi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.maxsi", lhs, rhs, location)
}

/// Creates an `arith.minsi` signed minimum operation.
///
/// # Arguments
///
/// * `lhs` - Left-hand operand.
/// * `rhs` - Right-hand operand.
/// * `location` - Source [`Location`].
#[must_use]
pub fn minsi<'c>(lhs: Value<'c, '_>, rhs: Value<'c, '_>, location: Location<'c>) -> Operation<'c> {
    binary_op("arith.minsi", lhs, rhs, location)
}

/// Creates an `arith.extsi` sign-extension cast operation.
///
/// # Arguments
///
/// * `operand` - Narrow integer operand.
/// * `r#type` - Wider destination integer [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn extsi<'c>(
    operand: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    cast_op("arith.extsi", operand, r#type, location)
}

/// Creates an `arith.extui` zero-extension cast operation.
///
/// # Arguments
///
/// * `operand` - Narrow integer operand.
/// * `r#type` - Wider destination integer [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn extui<'c>(
    operand: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    cast_op("arith.extui", operand, r#type, location)
}

/// Creates an `arith.trunci` integer truncation cast operation.
///
/// # Arguments
///
/// * `operand` - Wide integer operand.
/// * `r#type` - Narrow destination integer [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn trunci<'c>(
    operand: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    cast_op("arith.trunci", operand, r#type, location)
}

/// Creates an `arith.bitcast` bit-reinterpretation operation.
///
/// # Arguments
///
/// * `operand` - Input scalar operand.
/// * `r#type` - Same-width destination [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn bitcast<'c>(
    operand: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    cast_op("arith.bitcast", operand, r#type, location)
}

/// Creates an `arith.index_cast` operation between signless integers and `index`.
///
/// # Arguments
///
/// * `operand` - Integer or `index` operand.
/// * `r#type` - Destination `index` or integer [`Type`].
/// * `location` - Source [`Location`].
#[must_use]
pub fn index_cast<'c>(
    operand: Value<'c, '_>,
    r#type: Type<'c>,
    location: Location<'c>,
) -> Operation<'c> {
    cast_op("arith.index_cast", operand, r#type, location)
}
