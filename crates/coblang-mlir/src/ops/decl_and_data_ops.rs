//! Cohesive `decl_and_data_ops` submodule for `ops`.

use super::op_kinds_and_attrs::{i64_attr, str_attr};
use super::{
    AcceptSourceKind, ArithKind, BoundsCheckMode, CallDispatchKind, CharByteWidth,
    ClassConditionKind, CobolOpKind, CollatingSeqId, ExceptionBranches, FieldAttrDesc,
    FileVerbKind, InitPolicy, MoveEncodingKind, RelOp, RoundingMode, SignConditionKind,
    SizeErrorBranch, finish_op_build, llvm_ptr_type,
};
use crate::context::CobolMlirContext;
use coblang_common::Result;
use melior::ir::attribute::DenseI32ArrayAttribute;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Identifier, Location, Operation, Value};

/// Builder for `cobol.field_view` (`-> !llvm.ptr`).
#[derive(Debug)]
pub struct CobolFieldViewOp<'a> {
    /// Referenced `cobol.storage` symbol name.
    pub storage_sym: &'a str,
    /// Static byte offset from the start of `storage_sym`.
    pub byte_offset: u32,
    /// Byte length of the field window.
    pub byte_len: u32,
    /// Representation metadata.
    pub attr: FieldAttrDesc,
}

impl CobolFieldViewOp<'_> {
    /// Builds the `cobol.field_view` [`Operation`] producing a single `!llvm.ptr` result.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location of the place expression.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::FieldView;
        let ptr_ty = llvm_ptr_type(ctx);
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_attributes(&[
                str_attr(ctx, "storage_sym", self.storage_sym),
                i64_attr(ctx, "byte_offset", i64::from(self.byte_offset)),
                i64_attr(ctx, "byte_len", i64::from(self.byte_len)),
                i64_attr(ctx, "field_kind", i64::from(self.attr.kind_tag)),
                i64_attr(ctx, "digits", i64::from(self.attr.digits)),
                i64_attr(ctx, "scale", i64::from(self.attr.scale)),
            ])
            .add_results(&[ptr_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.subscript` (`-> !llvm.ptr`).
#[derive(Debug)]
pub struct CobolSubscriptOp<'c, 'a> {
    /// Base field view pointer (`!llvm.ptr`).
    pub base_ptr: Value<'c, 'a>,
    /// 1-based subscript index values (`i64`).
    pub indices: &'a [Value<'c, 'a>],
    /// Static element byte strides per dimension.
    pub strides: &'a [i32],
    /// Optional dynamic `OCCURS DEPENDING ON` upper bound (`i64`).
    pub odo_limit: Option<Value<'c, 'a>>,
    /// Runtime `EC-BOUND-SUBSCRIPT` check policy.
    pub bounds_mode: BoundsCheckMode,
}

impl<'c> CobolSubscriptOp<'c, '_> {
    /// Builds the `cobol.subscript` [`Operation`] producing `!llvm.ptr`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Subscript;
        let mut ops = Vec::with_capacity(2 + self.indices.len());
        ops.push(self.base_ptr);
        ops.extend_from_slice(self.indices);
        if let Some(lim) = self.odo_limit {
            ops.push(lim);
        }
        let strides_attr = DenseI32ArrayAttribute::new(ctx.raw(), self.strides);
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&ops)
            .add_attributes(&[
                (Identifier::new(ctx.raw(), "strides"), strides_attr.into()),
                str_attr(ctx, "bounds_mode", self.bounds_mode.as_str()),
            ])
            .add_results(&[llvm_ptr_type(ctx)]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.refmod` (`-> (!llvm.ptr, i64)`).
#[derive(Debug)]
pub struct CobolRefModOp<'c, 'a> {
    /// Base field view pointer (`!llvm.ptr`).
    pub view_ptr: Value<'c, 'a>,
    /// Base byte length (`i64`).
    pub base_len: Value<'c, 'a>,
    /// 1-based start character offset (`i64`).
    pub one_based_offset: Value<'c, 'a>,
    /// Optional explicit character length (`i64`).
    pub opt_char_len: Option<Value<'c, 'a>>,
    /// Character width unit.
    pub char_width: CharByteWidth,
    /// Runtime `EC-BOUND-REF-MOD` check policy.
    pub bounds_mode: BoundsCheckMode,
}

impl<'c> CobolRefModOp<'c, '_> {
    /// Builds the `cobol.refmod` [`Operation`] producing `(!llvm.ptr, i64)`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::RefMod;
        let mut ops = vec![self.view_ptr, self.base_len, self.one_based_offset];
        if let Some(len_val) = self.opt_char_len {
            ops.push(len_val);
        }
        let i64_ty = IntegerType::new(ctx.raw(), 64).into();
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&ops)
            .add_attributes(&[
                str_attr(ctx, "char_width", self.char_width.as_str()),
                str_attr(ctx, "bounds_mode", self.bounds_mode.as_str()),
            ])
            .add_results(&[llvm_ptr_type(ctx), i64_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.move`.
#[derive(Debug)]
pub struct CobolMoveOp<'c, 'a> {
    /// Source SSA value (`i32` for integer moves, `!llvm.ptr` for byte moves).
    pub src: Value<'c, 'a>,
    /// Destination field pointer (`!llvm.ptr`).
    pub dst_view: Value<'c, 'a>,
    /// Conversion/encoding flavor.
    pub encoding: MoveEncodingKind,
    /// Source byte length (`0` when `src` is an SSA integer).
    pub src_byte_len: u32,
    /// Destination byte length (`>= 1`).
    pub dst_byte_len: u32,
}

impl<'c> CobolMoveOp<'c, '_> {
    /// Builds the `cobol.move` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Move;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.src, self.dst_view])
            .add_attributes(&[
                str_attr(ctx, "encoding", self.encoding.as_str()),
                i64_attr(ctx, "src_byte_len", i64::from(self.src_byte_len)),
                i64_attr(ctx, "dst_byte_len", i64::from(self.dst_byte_len)),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.init`.
#[derive(Debug)]
pub struct CobolInitOp<'c, 'a> {
    /// Destination field pointer (`!llvm.ptr`).
    pub dst_view: Value<'c, 'a>,
    /// `INITIALIZE` mode.
    pub policy: InitPolicy,
    /// Byte length to fill.
    pub byte_len: u32,
    /// Fill byte (`0x00`, `0x30`, or `0x20`).
    pub fill_byte: u8,
}

impl<'c> CobolInitOp<'c, '_> {
    /// Builds the `cobol.init` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Init;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.dst_view])
            .add_attributes(&[
                str_attr(ctx, "policy", self.policy.as_str()),
                i64_attr(ctx, "byte_len", i64::from(self.byte_len)),
                i64_attr(ctx, "fill_byte", i64::from(self.fill_byte)),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.arith` (`-> i32`).
#[derive(Debug)]
pub struct CobolArithOp<'c, 'a> {
    /// Arithmetic operation kind.
    pub kind: ArithKind,
    /// Left operand (`i32` or field view).
    pub lhs: Value<'c, 'a>,
    /// Right operand (`i32` or field view).
    pub rhs: Value<'c, 'a>,
    /// Rounding policy.
    pub rounding: RoundingMode,
    /// `ON SIZE ERROR` policy.
    pub size_error: SizeErrorBranch,
}

impl<'c> CobolArithOp<'c, '_> {
    /// Builds the `cobol.arith` [`Operation`] producing `i32`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let op_kind = CobolOpKind::Arith;
        let i32_ty = IntegerType::new(ctx.raw(), 32).into();
        let builder = OperationBuilder::new(op_kind.op_name(), location)
            .add_operands(&[self.lhs, self.rhs])
            .add_attributes(&[
                str_attr(ctx, "arith_kind", self.kind.as_str()),
                str_attr(ctx, "rounding", self.rounding.as_str()),
                str_attr(ctx, "size_error", self.size_error.as_str()),
            ])
            .add_results(&[i32_ty]);
        finish_op_build(builder, op_kind.op_name())
    }
}

/// Builder for `cobol.div_rem`.
#[derive(Debug)]
pub struct CobolDivRemOp<'c, 'a> {
    /// Dividend field/value.
    pub dividend: Value<'c, 'a>,
    /// Divisor field/value.
    pub divisor: Value<'c, 'a>,
    /// Quotient destination view (`!llvm.ptr`).
    pub quotient_dst: Value<'c, 'a>,
    /// Remainder destination view (`!llvm.ptr`).
    pub remainder_dst: Value<'c, 'a>,
    /// Rounding policy.
    pub rounding: RoundingMode,
    /// `ON SIZE ERROR` policy.
    pub size_error: SizeErrorBranch,
}

impl<'c> CobolDivRemOp<'c, '_> {
    /// Builds the `cobol.div_rem` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::DivRem;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[
                self.dividend,
                self.divisor,
                self.quotient_dst,
                self.remainder_dst,
            ])
            .add_attributes(&[
                str_attr(ctx, "rounding", self.rounding.as_str()),
                str_attr(ctx, "size_error", self.size_error.as_str()),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.cmp` (`-> i1`).
#[derive(Debug)]
pub struct CobolCmpOp<'c, 'a> {
    /// Relational predicate.
    pub rel_op: RelOp,
    /// Left operand (`i32`).
    pub lhs: Value<'c, 'a>,
    /// Right operand (`i32`).
    pub rhs: Value<'c, 'a>,
    /// Collating sequence identifier.
    pub collating_seq: CollatingSeqId,
}

impl<'c> CobolCmpOp<'c, '_> {
    /// Builds the `cobol.cmp` [`Operation`] producing `i1`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Cmp;
        let i1_ty = IntegerType::new(ctx.raw(), 1).into();
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.lhs, self.rhs])
            .add_attributes(&[
                str_attr(ctx, "rel_op", self.rel_op.as_str()),
                i64_attr(ctx, "collating_seq", i64::from(self.collating_seq.0)),
            ])
            .add_results(&[i1_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.class_check` (`-> i1`).
#[derive(Debug)]
pub struct CobolClassCheckOp<'c, 'a> {
    /// Class condition kind.
    pub class_kind: ClassConditionKind,
    /// Subject field pointer (`!llvm.ptr`).
    pub view: Value<'c, 'a>,
    /// Subject byte length.
    pub byte_len: u32,
}

impl<'c> CobolClassCheckOp<'c, '_> {
    /// Builds the `cobol.class_check` [`Operation`] producing `i1`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::ClassCheck;
        let i1_ty = IntegerType::new(ctx.raw(), 1).into();
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.view])
            .add_attributes(&[
                str_attr(ctx, "class_kind", self.class_kind.as_str()),
                i64_attr(ctx, "byte_len", i64::from(self.byte_len)),
            ])
            .add_results(&[i1_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.sign_check` (`-> i1`).
#[derive(Debug)]
pub struct CobolSignCheckOp<'c, 'a> {
    /// Sign condition kind.
    pub sign_kind: SignConditionKind,
    /// Subject value or field view.
    pub view: Value<'c, 'a>,
}

impl<'c> CobolSignCheckOp<'c, '_> {
    /// Builds the `cobol.sign_check` [`Operation`] producing `i1`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::SignCheck;
        let i1_ty = IntegerType::new(ctx.raw(), 1).into();
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.view])
            .add_attributes(&[str_attr(ctx, "sign_kind", self.sign_kind.as_str())])
            .add_results(&[i1_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.perform_range`.
#[derive(Debug)]
pub struct CobolPerformRangeOp {
    /// Entry `ProcedureId` raw index.
    pub start_proc: u32,
    /// Inclusive exit `ProcedureId` raw index.
    pub end_proc: u32,
}

impl CobolPerformRangeOp {
    /// Builds the `cobol.perform_range` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        self.build_with_target_prog(None, ctx, location)
    }

    /// Builds `cobol.perform_range` optionally targeting an enclosing unit's dispatcher (`USE GLOBAL`).
    ///
    /// # Arguments
    ///
    /// * `target_prog` - Optional canonical symbol of an enclosing unit (`None` for the current unit).
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build_with_target_prog<'c>(
        self,
        target_prog: Option<&str>,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::PerformRange;
        let mut attrs = vec![
            i64_attr(ctx, "start_proc", i64::from(self.start_proc)),
            i64_attr(ctx, "end_proc", i64::from(self.end_proc)),
        ];
        if let Some(tp) = target_prog {
            attrs.push(str_attr(ctx, "target_prog", tp));
        }
        let builder = OperationBuilder::new(kind.op_name(), location).add_attributes(&attrs);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.alter`.
#[derive(Debug)]
pub struct CobolAlterOp {
    /// Altered paragraph `ProcedureId` raw index.
    pub altered_para: u32,
    /// New target `ProcedureId` raw index.
    pub new_target: u32,
}

impl CobolAlterOp {
    /// Builds the `cobol.alter` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Alter;
        let builder = OperationBuilder::new(kind.op_name(), location).add_attributes(&[
            i64_attr(ctx, "altered_para", i64::from(self.altered_para)),
            i64_attr(ctx, "new_target", i64::from(self.new_target)),
        ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.call`.
#[derive(Debug)]
pub struct CobolCallOp<'c, 'a> {
    /// Static vs dynamic dispatch mode.
    pub dispatch: CallDispatchKind,
    /// Canonical symbol (when `StaticSymbol`) or unquoted module name (when `DynamicLiteral`).
    pub callee: &'a str,
    /// Arguments (prefixed by dynamic name pointer/len when `DynamicValue`).
    pub args: &'a [Value<'c, 'a>],
    /// `ON EXCEPTION` branch policy.
    pub exception_branches: ExceptionBranches,
}

impl<'c> CobolCallOp<'c, '_> {
    /// Builds the `cobol.call` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Call;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.args)
            .add_attributes(&[
                str_attr(ctx, "dispatch", self.dispatch.as_str()),
                str_attr(ctx, "callee", self.callee),
                str_attr(ctx, "exception_branches", self.exception_branches.as_str()),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.cancel`.
#[derive(Debug)]
pub struct CobolCancelOp<'c, 'a> {
    /// Target module name pointer (`!llvm.ptr`).
    pub target: Value<'c, 'a>,
}

impl<'c> CobolCancelOp<'c, '_> {
    /// Builds the `cobol.cancel` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::Cancel;
        let builder = OperationBuilder::new(kind.op_name(), location).add_operands(&[self.target]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.display`.
#[derive(Debug)]
pub struct CobolDisplayOp<'c, 'a> {
    /// Flat alternating `[ptr_0, len_0, ptr_1, len_1, ...]` operands (`!llvm.ptr`, `i64`).
    pub ptr_len_pairs: &'a [Value<'c, 'a>],
    /// Per-item [`coblang_rt_core::FieldDisplayKind`] ABI tag (`i32`).
    pub item_kinds: &'a [i32],
    /// Per-item signed decimal scale (`i32`).
    pub item_scales: &'a [i32],
    /// Destination output device (`Stdout` vs `Stderr`).
    pub device: coblang_rt_core::OutputDevice,
    /// Trailing newline policy (`AdvanceLine` vs `NoAdvancing`).
    pub advancing: coblang_rt_core::LineAdvancing,
}

impl<'c> CobolDisplayOp<'c, '_> {
    /// Builds the `cobol.display` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Display;
        let kinds_attr = DenseI32ArrayAttribute::new(ctx.raw(), self.item_kinds);
        let scales_attr = DenseI32ArrayAttribute::new(ctx.raw(), self.item_scales);
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.ptr_len_pairs)
            .add_attributes(&[
                i64_attr(ctx, "device", i64::from(self.device.to_abi_code())),
                i64_attr(ctx, "advancing", i64::from(self.advancing.to_abi_code())),
                (Identifier::new(ctx.raw(), "item_kinds"), kinds_attr.into()),
                (
                    Identifier::new(ctx.raw(), "item_scales"),
                    scales_attr.into(),
                ),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.accept`.
#[derive(Debug)]
pub struct CobolAcceptOp<'c, 'a> {
    /// Destination field pointer (`!llvm.ptr`).
    pub dst: Value<'c, 'a>,
    /// Input source kind.
    pub source: AcceptSourceKind,
    /// Exception branch policy.
    pub exception_branches: ExceptionBranches,
}

impl<'c> CobolAcceptOp<'c, '_> {
    /// Builds the `cobol.accept` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Accept;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.dst])
            .add_attributes(&[
                str_attr(ctx, "source", self.source.as_str()),
                str_attr(ctx, "exception_branches", self.exception_branches.as_str()),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.string`.
#[derive(Debug)]
pub struct CobolStringOp<'c, 'a> {
    /// Destination buffer view (`!llvm.ptr`) and source/pointer operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolStringOp<'c, '_> {
    /// Builds the `cobol.string` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::StringVerb;
        let builder = OperationBuilder::new(kind.op_name(), location).add_operands(self.operands);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.unstring`.
#[derive(Debug)]
pub struct CobolUnstringOp<'c, 'a> {
    /// Source buffer view (`!llvm.ptr`) and destination/delimiter operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolUnstringOp<'c, '_> {
    /// Builds the `cobol.unstring` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::UnstringVerb;
        let builder = OperationBuilder::new(kind.op_name(), location).add_operands(self.operands);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.inspect`.
#[derive(Debug)]
pub struct CobolInspectOp<'c, 'a> {
    /// Target buffer view (`!llvm.ptr`) and tally/replace operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolInspectOp<'c, '_> {
    /// Builds the `cobol.inspect` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::Inspect;
        let builder = OperationBuilder::new(kind.op_name(), location).add_operands(self.operands);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.file_op`.
#[derive(Debug)]
pub struct CobolFileOp<'c, 'a> {
    /// File I/O verb selector.
    pub verb: FileVerbKind,
    /// `FileConnectorId` raw index.
    pub connector_id: u32,
    /// Optional record/key operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolFileOp<'c, '_> {
    /// Builds the `cobol.file_op` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::FileOp;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.operands)
            .add_attributes(&[
                str_attr(ctx, "verb", self.verb.as_str()),
                i64_attr(ctx, "connector_id", i64::from(self.connector_id)),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.sort_merge`.
#[derive(Debug)]
pub struct CobolSortMergeOp<'c, 'a> {
    /// Sort/merge file connector raw index.
    pub connector_id: u32,
    /// Optional record/table operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolSortMergeOp<'c, '_> {
    /// Builds the `cobol.sort_merge` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::SortMerge;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.operands)
            .add_attributes(&[i64_attr(ctx, "connector_id", i64::from(self.connector_id))]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.report`.
#[derive(Debug)]
pub struct CobolReportOp {
    /// `ReportId` raw index.
    pub report_id: u32,
    /// Action tag (`"initiate"`, `"generate"`, `"terminate"`).
    pub action: &'static str,
}

impl CobolReportOp {
    /// Builds the `cobol.report` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Report;
        let builder = OperationBuilder::new(kind.op_name(), location).add_attributes(&[
            i64_attr(ctx, "report_id", i64::from(self.report_id)),
            str_attr(ctx, "action", self.action),
        ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.screen`.
#[derive(Debug)]
pub struct CobolScreenOp<'c, 'a> {
    /// Action tag (`"display"` vs `"accept"`).
    pub action: &'static str,
    /// Screen descriptor operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolScreenOp<'c, '_> {
    /// Builds the `cobol.screen` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Screen;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.operands)
            .add_attributes(&[str_attr(ctx, "action", self.action)]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.xml_json`.
#[derive(Debug)]
pub struct CobolXmlJsonOp<'c, 'a> {
    /// Format/action tag (`"xml_parse"`, `"xml_generate"`, `"json_parse"`, `"json_generate"`).
    pub action: &'static str,
    /// Document/target operands.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolXmlJsonOp<'c, '_> {
    /// Builds the `cobol.xml_json` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::XmlJson;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.operands)
            .add_attributes(&[str_attr(ctx, "action", self.action)]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.set_return_code`.
#[derive(Debug)]
pub struct CobolSetReturnCodeOp<'c, 'a> {
    /// Signed 32-bit `RETURN-CODE` value (`i32`).
    pub code: Value<'c, 'a>,
}

impl<'c> CobolSetReturnCodeOp<'c, '_> {
    /// Builds the `cobol.set_return_code` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::SetReturnCode;
        let builder = OperationBuilder::new(kind.op_name(), location).add_operands(&[self.code]);
        finish_op_build(builder, kind.op_name())
    }
}
