//! MLIR Numeric & Move Fast-Path Classifier and Builder (`crates/coblang-mlir/src/opt_fastpath.rs`).
//!
//! Lowers fixed-length non-aliasing alphanumeric/group `MOVE`s directly to `llvm.intr.memcpy` + `llvm.intr.memset`,
//! and lowers `HirType::Index` (`INDEXED BY`), `FUNCTION MOD` / `FUNCTION REM`, and native `COMP-5` / `<= 37`-digit
//! fixed-scale `BINARY` arithmetic & comparisons to inline `i64` / `i128` `arith.*` operations.

use coblang_common::{DataItemId, PointerByteWidth, SourceSpan, SymbolId};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirBinOp, HirConstValue, HirDecimalSign, HirExpr,
    HirFigurative, HirM12Arg, HirM12Callee, HirM12FunctionCall, HirPlace, HirProgramFormatting,
    HirRounding, HirType, JustifiedSpec, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;

/// Fast-path source payload for fixed-length alphanumeric/group `MOVE`.
#[derive(Debug, Clone)]
pub enum FastAlphaSource<'a> {
    /// Static literal byte slice.
    Literal(&'a [u8]),
    /// Non-aliasing static-length [`HirPlace`].
    Place(&'a HirPlace),
}

/// Classified fast-path `MOVE` execution plan.
#[derive(Debug, Clone)]
pub enum FastMovePlan<'a> {
    /// `llvm.intr.memcpy` of `min(src_len, dst_len)` + trailing `llvm.intr.memset` with `pad_byte`.
    DirectCopyPad {
        /// Source literal or place.
        source: FastAlphaSource<'a>,
        /// Static source byte length.
        src_len: u32,
        /// Static destination byte length (`>= 1`).
        dst_len: u32,
        /// Trailing space pad byte (`0x20` ASCII, `0x40` EBCDIC).
        pad_byte: u8,
    },
    /// Single `llvm.intr.memset` across `dst_len` bytes (`SPACE`, `ZERO`, `LOW-VALUE`, `HIGH-VALUE`, `QUOTE`).
    FigurativeFill {
        /// Static destination byte length (`>= 1`).
        dst_len: u32,
        /// Repeated fill byte.
        fill_byte: u8,
    },
}

/// Remainder sign semantics for inline integer `FUNCTION MOD` vs `FUNCTION REM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuloSemantics {
    /// ISO COBOL `FUNCTION MOD(a, b)` (`a - b * FLOOR(a / b)`; non-zero remainder takes the sign of `b`).
    FlooredIsoMod,
    /// ISO COBOL `FUNCTION REM(a, b)` (`a - b * INTEGER-PART(a / b)`; non-zero remainder takes the sign of `a`).
    TruncatedIsoRem,
}

/// Machine integer SSA evaluation width selected for [`FastIntArithPlan`] and fast integer comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastIntWidth {
    /// Native 64-bit signed SSA arithmetic (`i64`) when every intermediate and bound fits in `[i64::MIN..=i64::MAX]`.
    I64,
    /// Extended 128-bit signed SSA arithmetic (`i128`) when intermediate results or bounds exceed signed `i64`.
    I128,
}

/// Binary arithmetic operator inside a [`FastIntExpr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastIntBinOp {
    /// Checked `i64` / `i128` addition (`arith.addi`).
    Add,
    /// Checked `i64` / `i128` subtraction (`arith.subi`).
    Sub,
    /// Checked `i64` / `i128` multiplication (`arith.muli`).
    Mul,
    /// Signed `i64` / `i128` truncating division (`arith.divsi` guarded by `rhs != 0`).
    Div,
}

/// Verified fixed-scale integer expression tree lowered to inline `i64` / `i128` SSA operations.
#[derive(Debug, Clone)]
pub enum FastIntExpr<'a> {
    /// Immediate scaled `i128` constant.
    Const(i128),
    /// Native-endian `BinaryInt` or `Index` load (`1`, `2`, `4`, or `8` bytes, signed or unsigned).
    LoadBinary {
        /// Source [`HirPlace`].
        place: &'a HirPlace,
        /// Storage byte width (`1`, `2`, `4`, or `8`).
        byte_width: u8,
        /// Signed vs unsigned integer extension.
        sign: Signedness,
    },
    /// Checked unary negation (`0 - inner`).
    Neg(Box<Self>),
    /// Binary integer operation.
    Binary {
        /// Operator kind.
        op: FastIntBinOp,
        /// Left operand.
        lhs: Box<Self>,
        /// Right operand.
        rhs: Box<Self>,
    },
    /// Inline unscaled integer `FUNCTION MOD(dividend, divisor)` or `FUNCTION REM(dividend, divisor)`.
    IntModRem {
        /// Floored (`MOD`) vs truncating (`REM`) remainder semantics.
        semantics: ModuloSemantics,
        /// Unscaled integer dividend expression.
        dividend: Box<Self>,
        /// Unscaled integer divisor expression.
        divisor: Box<Self>,
        /// Interned ISO exception location (`"<unit>; <proc>; <line>"`) for `EC-ARGUMENT-FUNCTION` on zero divisor.
        location_sym: SymbolId,
        /// Source span of the intrinsic call.
        span: SourceSpan,
    },
}

impl FastIntExpr<'_> {
    /// Returns `true` if `self` contains any [`FastIntBinOp::Div`] node that could divide by zero at runtime.
    #[must_use]
    pub fn has_div(&self) -> bool {
        fast_expr_has_div(self)
    }
}

/// Storage truncation/overflow bound rule for a [`FastIntArithPlan`] destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastIntBoundRule {
    /// `COMP-5` / `INDEX` / `-fnotrunc` hardware integer bounds (`[min_val..=max_val]`).
    FullBinary {
        /// Inclusive minimum representable integer (`0` when unsigned).
        min_val: i128,
        /// Inclusive maximum representable integer.
        max_val: i128,
    },
    /// `PIC 9(d)` decimal modulo / capacity bound (`10^digits`).
    PicModulo {
        /// Exact `10^digits` modulus (`>= 10`).
        modulus: i128,
    },
}

/// Verified inline `i64` / `i128` arithmetic lowering plan for `HirStmt::AssignArith` and `HirStmt::Move`.
#[derive(Debug, Clone)]
pub struct FastIntArithPlan<'a> {
    /// Destination native `BinaryInt` or `Index` place.
    pub dst_place: &'a HirPlace,
    /// Destination byte width (`1`, `2`, `4`, or `8`).
    pub dst_byte_width: u8,
    /// Destination signedness (`Unsigned` takes `|res|` before storing/checking).
    pub dst_sign: Signedness,
    /// Overflow/modulo rule.
    pub bound_rule: FastIntBoundRule,
    /// Verified integer expression tree.
    pub expr: FastIntExpr<'a>,
    /// Selected SSA evaluation width (`I64` when all intermediate values and bounds fit in signed `i64`).
    pub width: FastIntWidth,
}

/// Attempts to classify `MOVE src TO dst` into a zero-runtime-call [`FastMovePlan`].
///
/// # Arguments
///
/// * `src` - Source HIR expression.
/// * `dst` - Destination HIR place.
/// * `src_root` - Optional root `01`/`77` [`DataItemId`] of `src` (when `src` is a place).
/// * `dst_root` - Root `01`/`77` [`DataItemId`] of `dst`.
/// * `fmt` - Program formatting conventions (determines ASCII `0x20` vs EBCDIC `0x40` space byte).
#[must_use]
pub fn try_classify_fast_move<'a>(
    src: &'a HirExpr,
    dst: &'a HirPlace,
    src_root: Option<DataItemId>,
    dst_root: DataItemId,
    fmt: HirProgramFormatting,
) -> Option<FastMovePlan<'a>> {
    if dst.refmod.is_some() || !is_left_justified_alpha_or_group(&dst.effective_ty) {
        return None;
    }
    let dst_len = dst.effective_ty.static_byte_size().max(1);
    let (space_byte, zero_byte, quote_byte) =
        crate::lower_m17::single_byte_figuratives_for_fmt(fmt);

    match src {
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Bytes(bytes) => Some(FastMovePlan::DirectCopyPad {
                source: FastAlphaSource::Literal(bytes),
                src_len: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
                dst_len,
                pad_byte: space_byte,
            }),
            HirConstValue::Figurative(fig) => {
                let fill_byte = match fig {
                    HirFigurative::Space => Some(space_byte),
                    HirFigurative::Zero => Some(zero_byte),
                    HirFigurative::HighValue => Some(0xFF),
                    HirFigurative::LowValue | HirFigurative::Null => Some(0x00),
                    HirFigurative::Quote => Some(quote_byte),
                    HirFigurative::All(pat) => match pat.as_slice() {
                        [single] => Some(*single),
                        _ => None,
                    },
                }?;
                Some(FastMovePlan::FigurativeFill { dst_len, fill_byte })
            }
            _ => None,
        },
        HirExpr::Place(sp) => {
            if sp.refmod.is_some()
                || src_root.is_none()
                || src_root == Some(dst_root)
                || !is_any_alpha_or_group(&sp.effective_ty)
            {
                return None;
            }
            Some(FastMovePlan::DirectCopyPad {
                source: FastAlphaSource::Place(sp),
                src_len: sp.effective_ty.static_byte_size().max(1),
                dst_len,
                pad_byte: space_byte,
            })
        }
        _ => None,
    }
}

/// Returns `true` if `ty` is a left-justified `Alphanumeric`, `Alphabetic`, or static `Group`.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
const fn is_left_justified_alpha_or_group(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Alphanumeric {
            justified: JustifiedSpec::Left,
            ..
        } | HirType::Alphabetic {
            justified: JustifiedSpec::Left,
            ..
        } | HirType::Group {
            odo_presence: DynamicOdoPresence::StaticSize,
            ..
        }
    )
}

/// Returns `true` if `ty` is `Alphanumeric`, `Alphabetic` (either justification), `AlphanumericEdited`, or static `Group`.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
const fn is_any_alpha_or_group(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Alphanumeric { .. }
            | HirType::Alphabetic { .. }
            | HirType::AlphanumericEdited { .. }
            | HirType::Group {
                odo_presence: DynamicOdoPresence::StaticSize,
                ..
            }
    )
}

/// Attempts to classify a single-target unrounded `AssignArith` into an inline `i128` [`FastIntArithPlan`].
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` list.
/// * `expr` - Right-hand arithmetic expression.
/// * `interner` - Symbol interner for literal text decoding.
#[must_use]
pub fn try_classify_fast_int_arith<'a>(
    targets: &'a [(HirPlace, HirRounding)],
    expr: &'a HirExpr,
    interner: &SymbolInterner,
) -> Option<FastIntArithPlan<'a>> {
    try_classify_fast_int_arith_for_target(targets, expr, interner, PointerByteWidth::Bytes8)
}

/// Attempts to classify a single-target unrounded `AssignArith` parameterized by target `ptr_width`.
///
/// # Arguments
///
/// * `targets` - Target `(HirPlace, HirRounding)` list.
/// * `expr` - Right-hand arithmetic expression.
/// * `interner` - Symbol interner for literal text decoding.
/// * `ptr_width` - Target pointer and `INDEX` storage byte width (`Bytes4` on `wasm32-*`, `Bytes8` on 64-bit).
#[must_use]
pub fn try_classify_fast_int_arith_for_target<'a>(
    targets: &'a [(HirPlace, HirRounding)],
    expr: &'a HirExpr,
    interner: &SymbolInterner,
    ptr_width: PointerByteWidth,
) -> Option<FastIntArithPlan<'a>> {
    let [(dst_place, HirRounding::Truncate)] = targets else {
        return None;
    };
    try_classify_fast_int_move_for_target(dst_place, expr, interner, ptr_width)
}

/// Minimum signed 32-bit value widened to `i128` for `ILP32` `USAGE INDEX` bound checks.
const I32_MIN_128: i128 = i32::MIN as i128;

/// Maximum signed 32-bit value widened to `i128` for `ILP32` `USAGE INDEX` bound checks.
const I32_MAX_128: i128 = i32::MAX as i128;

/// Minimum signed 64-bit value widened to `i128` for interval bound checks.
const I64_MIN_128: i128 = i64::MIN as i128;

/// Maximum signed 64-bit value widened to `i128` for interval bound checks.
const I64_MAX_128: i128 = i64::MAX as i128;

/// Attempts to classify `MOVE src TO dst` (or single-target unrounded `AssignArith` / `SET`) into an inline `i64`/`i128` [`FastIntArithPlan`].
///
/// # Arguments
///
/// * `dst_place` - Destination [`HirPlace`] (`HirType::Index` or native `HirType::BinaryInt`).
/// * `expr` - Source or right-hand expression.
/// * `interner` - Symbol interner for literal text decoding.
#[must_use]
pub fn try_classify_fast_int_move<'a>(
    dst_place: &'a HirPlace,
    expr: &'a HirExpr,
    interner: &SymbolInterner,
) -> Option<FastIntArithPlan<'a>> {
    try_classify_fast_int_move_for_target(dst_place, expr, interner, PointerByteWidth::Bytes8)
}

/// Attempts to classify `MOVE src TO dst` parameterized by target `ptr_width` (`4`-byte vs `8`-byte `HirType::Index`).
///
/// # Arguments
///
/// * `dst_place` - Destination [`HirPlace`] (`HirType::Index` or native `HirType::BinaryInt`).
/// * `expr` - Source or right-hand expression.
/// * `interner` - Symbol interner for literal text decoding.
/// * `ptr_width` - Target pointer and `INDEX` byte width.
#[must_use]
pub fn try_classify_fast_int_move_for_target<'a>(
    dst_place: &'a HirPlace,
    expr: &'a HirExpr,
    interner: &SymbolInterner,
    ptr_width: PointerByteWidth,
) -> Option<FastIntArithPlan<'a>> {
    if dst_place.refmod.is_some() {
        return None;
    }
    let idx_bw = ptr_width.as_u8();
    let (idx_min, idx_max) = if ptr_width == PointerByteWidth::Bytes4 {
        (I32_MIN_128, I32_MAX_128)
    } else {
        (I64_MIN_128, I64_MAX_128)
    };
    let (dst_byte_width, dst_sign, target_scale, bound_rule) = match &dst_place.effective_ty {
        HirType::Index => (
            idx_bw,
            Signedness::Signed,
            0_i16,
            FastIntBoundRule::FullBinary {
                min_val: idx_min,
                max_val: idx_max,
            },
        ),
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian: BinaryEndianness::Native,
            trunc,
        } => {
            if !matches!(*byte_width, 1 | 2 | 4 | 8) || digits.get() > 37 {
                return None;
            }
            let rule = match trunc {
                TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc => {
                    let (min_val, max_val) = hardware_bounds(*byte_width, *sign).unwrap_or((0, 0));
                    FastIntBoundRule::FullBinary { min_val, max_val }
                }
                TruncationPolicy::TruncateToPic => {
                    let modulus = pow10_i128(digits.get()).unwrap_or(10);
                    FastIntBoundRule::PicModulo { modulus }
                }
            };
            (*byte_width, *sign, scale.get(), rule)
        }
        _ => return None,
    };
    let fast_expr = lower_fast_int_expr(expr, target_scale, interner, ptr_width)?;
    let width = select_fast_plan_width(&fast_expr, dst_sign, bound_rule);
    Some(FastIntArithPlan {
        dst_place,
        dst_byte_width,
        dst_sign,
        bound_rule,
        expr: fast_expr,
        width,
    })
}

/// Attempts to classify a numeric or index relational comparison `lhs <op> rhs` into exact inline [`FastIntExpr`] operands.
///
/// Rejects trees containing `Div` so intermediate fractional quotients (`5 / 2 = 2.5`) preserve full decimal precision.
///
/// # Arguments
///
/// * `lhs` - Left numeric or index expression.
/// * `rhs` - Right numeric or index expression.
/// * `interner` - Symbol interner.
#[must_use]
pub fn try_classify_fast_int_cmp<'a>(
    lhs: &'a HirExpr,
    rhs: &'a HirExpr,
    interner: &SymbolInterner,
) -> Option<(FastIntExpr<'a>, FastIntExpr<'a>)> {
    try_classify_fast_int_cmp_for_target(lhs, rhs, interner, PointerByteWidth::Bytes8)
}

/// Attempts to classify a numeric or index relational comparison `lhs <op> rhs` parameterized by target `ptr_width`.
///
/// # Arguments
///
/// * `lhs` - Left numeric or index expression.
/// * `rhs` - Right numeric or index expression.
/// * `interner` - Symbol interner.
/// * `ptr_width` - Target pointer and `INDEX` byte width.
#[must_use]
pub fn try_classify_fast_int_cmp_for_target<'a>(
    lhs: &'a HirExpr,
    rhs: &'a HirExpr,
    interner: &SymbolInterner,
    ptr_width: PointerByteWidth,
) -> Option<(FastIntExpr<'a>, FastIntExpr<'a>)> {
    let fl = lower_fast_int_expr(lhs, 0, interner, ptr_width)?;
    let fr = lower_fast_int_expr(rhs, 0, interner, ptr_width)?;
    if fast_expr_has_div(&fl) || fast_expr_has_div(&fr) {
        return None;
    }
    Some((fl, fr))
}

/// Selects [`FastIntWidth::I64`] when both `lhs` and `rhs` evaluate without signed 64-bit overflow, else [`FastIntWidth::I128`].
///
/// # Arguments
///
/// * `lhs` - Left classified integer expression.
/// * `rhs` - Right classified integer expression.
#[must_use]
pub fn select_fast_cmp_width(lhs: &FastIntExpr<'_>, rhs: &FastIntExpr<'_>) -> FastIntWidth {
    if expr_bounds_i64_safe(lhs).is_some() && expr_bounds_i64_safe(rhs).is_some() {
        FastIntWidth::I64
    } else {
        FastIntWidth::I128
    }
}

/// Returns `true` if `expr` contains any [`FastIntBinOp::Div`] node.
///
/// # Arguments
///
/// * `expr` - Candidate integer expression tree.
fn fast_expr_has_div(expr: &FastIntExpr<'_>) -> bool {
    match expr {
        FastIntExpr::Const(_) | FastIntExpr::LoadBinary { .. } | FastIntExpr::IntModRem { .. } => {
            false
        }
        FastIntExpr::Neg(inner) => fast_expr_has_div(inner),
        FastIntExpr::Binary { op, lhs, rhs } => {
            *op == FastIntBinOp::Div || fast_expr_has_div(lhs) || fast_expr_has_div(rhs)
        }
    }
}

/// Recursively classifies `expr` at fixed scale `expected_scale` (`Mul`/`Div`/`Mod`/`Rem` require `expected_scale == 0`).
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `expected_scale` - Required fixed decimal scale (`0` for unscaled integers).
/// * `interner` - Symbol interner.
/// * `ptr_width` - Target pointer and `INDEX` byte width.
fn lower_fast_int_expr<'a>(
    expr: &'a HirExpr,
    expected_scale: i16,
    interner: &SymbolInterner,
    ptr_width: PointerByteWidth,
) -> Option<FastIntExpr<'a>> {
    match expr {
        HirExpr::Place(pl) => {
            if pl.refmod.is_some() {
                return None;
            }
            match &pl.effective_ty {
                HirType::Index if expected_scale == 0 => Some(FastIntExpr::LoadBinary {
                    place: pl,
                    byte_width: ptr_width.as_u8(),
                    sign: Signedness::Signed,
                }),
                HirType::BinaryInt {
                    byte_width,
                    scale,
                    sign,
                    endian: BinaryEndianness::Native,
                    ..
                } if matches!(*byte_width, 1 | 2 | 4 | 8) && scale.get() == expected_scale => {
                    Some(FastIntExpr::LoadBinary {
                        place: pl,
                        byte_width: *byte_width,
                        sign: *sign,
                    })
                }
                _ => None,
            }
        }
        HirExpr::Const { value, .. } => {
            let scaled = const_to_scaled_i128(value, expected_scale, interner)?;
            if scaled.unsigned_abs() > (i64::MAX as u128) + 1 {
                return None;
            }
            Some(FastIntExpr::Const(scaled))
        }
        HirExpr::Neg(operand) => {
            let inner = lower_fast_int_expr(operand, expected_scale, interner, ptr_width)?;
            Some(FastIntExpr::Neg(Box::new(inner)))
        }
        HirExpr::Binary { op, lhs, rhs, .. } => {
            let bin_op = match op {
                HirBinOp::Add => FastIntBinOp::Add,
                HirBinOp::Sub => FastIntBinOp::Sub,
                HirBinOp::Mul if expected_scale == 0 => FastIntBinOp::Mul,
                HirBinOp::Div if expected_scale == 0 => FastIntBinOp::Div,
                _ => return None,
            };
            let l = lower_fast_int_expr(lhs, expected_scale, interner, ptr_width)?;
            let r = lower_fast_int_expr(rhs, expected_scale, interner, ptr_width)?;
            if matches!(bin_op, FastIntBinOp::Mul | FastIntBinOp::Div)
                && (!is_63bit_bounded(&l, 0) || !is_63bit_bounded(&r, 0))
            {
                return None;
            }
            Some(FastIntExpr::Binary {
                op: bin_op,
                lhs: Box::new(l),
                rhs: Box::new(r),
            })
        }
        HirExpr::M12Call(call) if expected_scale == 0 && call.refmod.is_none() => {
            lower_fast_mod_rem_call(call, interner, ptr_width)
        }
        _ => None,
    }
}

/// Classifies an unscaled two-argument `FUNCTION MOD(a, b)` or `FUNCTION REM(a, b)` intrinsic call.
///
/// # Arguments
///
/// * `call` - Resolved [`HirM12FunctionCall`].
/// * `interner` - Symbol interner for constant arguments.
/// * `ptr_width` - Target pointer and `INDEX` byte width.
fn lower_fast_mod_rem_call<'a>(
    call: &'a HirM12FunctionCall,
    interner: &SymbolInterner,
    ptr_width: PointerByteWidth,
) -> Option<FastIntExpr<'a>> {
    let HirM12Callee::Intrinsic { abi_code } = call.callee else {
        return None;
    };
    let semantics = if abi_code == IntrinsicId::Mod.to_abi_code() {
        ModuloSemantics::FlooredIsoMod
    } else if abi_code == IntrinsicId::Rem.to_abi_code() {
        ModuloSemantics::TruncatedIsoRem
    } else {
        return None;
    };
    let [HirM12Arg::Expr(lhs), HirM12Arg::Expr(rhs)] = call.args.as_slice() else {
        return None;
    };
    let dividend = lower_fast_int_expr(lhs, 0, interner, ptr_width)?;
    let divisor = lower_fast_int_expr(rhs, 0, interner, ptr_width)?;
    if fast_expr_has_div(&dividend)
        || fast_expr_has_div(&divisor)
        || !is_63bit_bounded(&dividend, 0)
        || !is_63bit_bounded(&divisor, 0)
    {
        return None;
    }
    Some(FastIntExpr::IntModRem {
        semantics,
        dividend: Box::new(dividend),
        divisor: Box::new(divisor),
        location_sym: call.location_sym,
        span: call.span,
    })
}

/// Returns `true` if `e` is guaranteed to fit within a signed 63-bit integer magnitude so `i128` `Mul`/`Div`/`Mod`/`Rem` cannot overflow.
///
/// # Arguments
///
/// * `e` - Candidate integer subexpression.
/// * `depth` - Current `Add`/`Sub`/`Neg` nesting depth (`<= 4`).
fn is_63bit_bounded(e: &FastIntExpr<'_>, depth: u8) -> bool {
    match e {
        FastIntExpr::Const(v) => {
            if depth == 0 {
                true
            } else {
                v.unsigned_abs() <= u128::from(u32::MAX)
            }
        }
        FastIntExpr::LoadBinary {
            byte_width, sign, ..
        } => {
            if depth == 0 {
                *byte_width <= 4 || *sign == Signedness::Signed
            } else {
                *byte_width <= 4
            }
        }
        FastIntExpr::Neg(inner) => depth < 4 && is_63bit_bounded(inner, depth + 1),
        FastIntExpr::Binary {
            op: FastIntBinOp::Add | FastIntBinOp::Sub,
            lhs,
            rhs,
        } => depth < 4 && is_63bit_bounded(lhs, depth + 1) && is_63bit_bounded(rhs, depth + 1),
        FastIntExpr::Binary { .. } => false,
        FastIntExpr::IntModRem { divisor, .. } => is_63bit_bounded(divisor, depth),
    }
}

/// Selects [`FastIntWidth::I64`] when `expr`, unsigned magnitude conversion, and `bound_rule` all fit within signed `i64`.
///
/// # Arguments
///
/// * `expr` - Classified integer expression.
/// * `dst_sign` - Target signedness.
/// * `bound_rule` - Target overflow/modulo bound rule.
fn select_fast_plan_width(
    expr: &FastIntExpr<'_>,
    dst_sign: Signedness,
    bound_rule: FastIntBoundRule,
) -> FastIntWidth {
    let Some((lo, _hi)) = expr_bounds_i64_safe(expr) else {
        return FastIntWidth::I128;
    };
    if dst_sign == Signedness::Unsigned && lo <= I64_MIN_128 {
        return FastIntWidth::I128;
    }
    let rule_fits = match bound_rule {
        FastIntBoundRule::FullBinary { max_val, .. } => max_val <= I64_MAX_128,
        FastIntBoundRule::PicModulo { modulus } => modulus <= I64_MAX_128,
    };
    if rule_fits {
        FastIntWidth::I64
    } else {
        FastIntWidth::I128
    }
}

/// Returns `Some((lo, hi))` iff `lo >= i64::MIN` and `hi <= i64::MAX`.
///
/// # Arguments
///
/// * `lo` - Lower interval bound in `i128`.
/// * `hi` - Upper interval bound in `i128`.
const fn check_i64_interval(lo: i128, hi: i128) -> Option<(i128, i128)> {
    if lo >= I64_MIN_128 && hi <= I64_MAX_128 {
        Some((lo, hi))
    } else {
        None
    }
}

/// Computes exact worst-case `[lo, hi]` interval bounds for `expr`, returning `None` if any node can overflow signed `i64`.
///
/// # Arguments
///
/// * `expr` - Classified integer expression tree.
fn expr_bounds_i64_safe(expr: &FastIntExpr<'_>) -> Option<(i128, i128)> {
    match expr {
        FastIntExpr::Const(v) => check_i64_interval(*v, *v),
        FastIntExpr::LoadBinary {
            byte_width, sign, ..
        } => {
            let default_bounds = (I64_MIN_128, i128::from(u64::MAX));
            let (lo, hi) = hardware_bounds(*byte_width, *sign).unwrap_or(default_bounds);
            check_i64_interval(lo, hi)
        }
        FastIntExpr::Neg(inner) => {
            let (lo, hi) = expr_bounds_i64_safe(inner)?;
            check_i64_interval(-hi, -lo)
        }
        FastIntExpr::Binary { op, lhs, rhs } => {
            let (l_lo, l_hi) = expr_bounds_i64_safe(lhs)?;
            let (r_lo, r_hi) = expr_bounds_i64_safe(rhs)?;
            match op {
                FastIntBinOp::Add => check_i64_interval(l_lo + r_lo, l_hi + r_hi),
                FastIntBinOp::Sub => check_i64_interval(l_lo - r_hi, l_hi - r_lo),
                FastIntBinOp::Mul => {
                    let p1 = l_lo * r_lo;
                    let p2 = l_lo * r_hi;
                    let p3 = l_hi * r_lo;
                    let p4 = l_hi * r_hi;
                    check_i64_interval(p1.min(p2).min(p3).min(p4), p1.max(p2).max(p3).max(p4))
                }
                FastIntBinOp::Div => {
                    let max_mag = (-l_lo).max(l_hi);
                    check_i64_interval(-max_mag, max_mag)
                }
            }
        }
        FastIntExpr::IntModRem {
            dividend, divisor, ..
        } => {
            let _ignored = expr_bounds_i64_safe(dividend)?;
            let (r_lo, r_hi) = expr_bounds_i64_safe(divisor)?;
            let max_div = r_lo.unsigned_abs().max(r_hi.unsigned_abs());
            let max_rem = i128::try_from(max_div.saturating_sub(1)).unwrap_or(0);
            Some((-max_rem, max_rem))
        }
    }
}

/// Converts a constant literal to an exact `i128` at `expected_scale` if representable without fractional loss.
///
/// # Arguments
///
/// * `val` - Constant literal value.
/// * `expected_scale` - Required scale (`value * 10^expected_scale`).
/// * `interner` - Symbol interner.
fn const_to_scaled_i128(
    val: &HirConstValue,
    expected_scale: i16,
    interner: &SymbolInterner,
) -> Option<i128> {
    match val {
        HirConstValue::Figurative(HirFigurative::Zero) => Some(0),
        HirConstValue::Decimal { text, scale, sign } => {
            interner.resolve_original(*text).ok().and_then(|raw| {
                let raw_txt = raw.trim();
                let is_neg = *sign == HirDecimalSign::Negative || raw_txt.starts_with('-');
                let clean = raw_txt.trim_start_matches(['+', '-']);
                clean.parse::<i128>().ok().and_then(|mag| {
                    let signed_raw = if is_neg { -mag } else { mag };
                    apply_scale_shift(signed_raw, scale.get(), expected_scale)
                })
            })
        }
        _ => None,
    }
}

/// Rescales `mantissa * 10^(-src_scale)` to `expected_scale` without loss, returning `None` if fractional bits would drop.
///
/// # Arguments
///
/// * `mantissa` - Unscaled integer mantissa.
/// * `src_scale` - Source scale.
/// * `expected_scale` - Target scale.
fn apply_scale_shift(mantissa: i128, src_scale: i16, expected_scale: i16) -> Option<i128> {
    let diff = i32::from(expected_scale) - i32::from(src_scale);
    match diff.cmp(&0) {
        core::cmp::Ordering::Equal => Some(mantissa),
        core::cmp::Ordering::Greater => u8::try_from(diff)
            .ok()
            .and_then(pow10_i128)
            .and_then(|factor| mantissa.checked_mul(factor)),
        core::cmp::Ordering::Less => u8::try_from(-diff)
            .ok()
            .and_then(pow10_i128)
            .filter(|&factor| mantissa % factor == 0)
            .map(|factor| mantissa / factor),
    }
}

/// Returns `10^exp` as `i128` for `exp <= 37`.
///
/// # Arguments
///
/// * `exp` - Decimal exponent (`0..=37`).
#[must_use]
pub const fn pow10_i128(exp: u8) -> Option<i128> {
    if exp > 37 {
        None
    } else {
        Some(10_i128.pow(exp as u32))
    }
}

/// Returns `(min_val, max_val)` in `i128` for a `byte_width` (`1`, `2`, `4`, `8`) integer.
///
/// # Arguments
///
/// * `byte_width` - Storage width (`1`, `2`, `4`, or `8`).
/// * `sign` - Signed vs unsigned.
#[must_use]
pub const fn hardware_bounds(byte_width: u8, sign: Signedness) -> Option<(i128, i128)> {
    match (byte_width, sign) {
        (1, Signedness::Signed) => Some((i8::MIN as i128, i8::MAX as i128)),
        (1, Signedness::Unsigned) => Some((0, u8::MAX as i128)),
        (2, Signedness::Signed) => Some((i16::MIN as i128, i16::MAX as i128)),
        (2, Signedness::Unsigned) => Some((0, u16::MAX as i128)),
        (4, Signedness::Signed) => Some((i32::MIN as i128, i32::MAX as i128)),
        (4, Signedness::Unsigned) => Some((0, u32::MAX as i128)),
        (8, Signedness::Signed) => Some((i64::MIN as i128, i64::MAX as i128)),
        (8, Signedness::Unsigned) => Some((0, u64::MAX as i128)),
        _ => None,
    }
}
