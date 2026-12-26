//! Strongly-typed fixed-point decimal IR planner, inline `COMP-3` / `ZonedDecimal` codecs,
//! `Bits64` / `Bits128` / `Bits256` scaled `ROUNDED` arithmetic, and basic-block SSA register cache.

#![forbid(unsafe_code)]

/// Submodule `bcd_comp3` of `fast_decimal`.
mod bcd_comp3;
/// Submodule `binary_and_rescale` of `fast_decimal`.
pub mod binary_and_rescale;
/// Submodule `outlined_helpers` of `fast_decimal`.
pub mod outlined_helpers;
/// Submodule `outlined_helpers_part2` of `fast_decimal`.
pub mod outlined_helpers_part2;
/// Submodule `policy_and_plan` of `fast_decimal`.
pub mod policy_and_plan;
/// Submodule `pow10_math` of `fast_decimal`.
pub mod pow10_math;
/// Submodule `zoned_overpunch` of `fast_decimal`.
pub mod zoned_overpunch;

use crate::opt_fastpath::ModuloSemantics;
use coblang_common::{
    DataItemId, DecimalOutlineDigitThreshold, DigitCount, OptimizationLevel, PackedByteLen,
    SourceSpan,
};
use coblang_decimal::OverpunchDialect;
use coblang_hir::{HirPlace, HirRounding, HirStmt, NumericSignSpec, Signedness, TruncationPolicy};
use coblang_pic::FastNumericEditTemplate;
use melior::ir::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) use self::binary_and_rescale::eval_fast_decimal_load_with_sign;
pub(crate) use self::outlined_helpers::{
    collect_fast_decimal_expr_loads, collect_fast_decimal_plan_accesses, emit_fast_decimal_arith,
    emit_fast_decimal_cmp, emit_pack_signed_fast_decimal_value, is_inline_simd_scatter_eligible,
};
pub(crate) use self::outlined_helpers_part2::emit_inline_fast_numeric_edited_move;
pub use self::policy_and_plan::{
    classify_fast_decimal_expr, classify_fast_decimal_load, classify_fast_decimal_store,
    overpunch_dialect_for_formatting, try_classify_fast_decimal_arith,
    try_classify_fast_decimal_cmp,
};
pub(crate) use self::policy_and_plan::{compute_non_aliased_fast_items, emit_uint256_const};
pub(crate) use self::pow10_math::emit_unpack_unsigned_zoned_ascii;
pub use self::pow10_math::udiv_rem_u128_by_pow10_split64;
pub(crate) use self::zoned_overpunch::{eval_fast_decimal_expr, eval_fast_decimal_expr_ok};

/// Policy controlling inline vs. module-outlined MLIR emission for wide `19..=37`-digit fixed-point operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FastDecimalLoweringPolicy {
    /// Active compiler [`OptimizationLevel`].
    pub opt_level: OptimizationLevel,
    /// Digit threshold (`1..=38`) at or above which codecs and wide `div_rem_pow10_rounded` helpers are outlined.
    pub outline_threshold: DecimalOutlineDigitThreshold,
}

/// SSA integer width selected statically from worst-case decimal digit count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FastNumericWidth {
    /// 64-bit integer SSA (`<= 18` decimal digits; `10^18 < i64::MAX`).
    Bits64,
    /// 128-bit integer SSA (`19..=37` decimal digits; `10^37 < i128::MAX`).
    Bits128,
    /// 256-bit integer SSA (`38..=75` decimal digits; `10^75 < i256::MAX`).
    Bits256,
}

/// Sign nibble encoding convention for `COMP-3` / `PACKED-DECIMAL` / `COMP-6` storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackedSignRule {
    /// Standard signed `COMP-3` (`0x0C` positive/zero, `0x0D` negative; `0x0B | 0x0D` negative on unpack).
    SignedStandard,
    /// Standard unsigned `COMP-3` (`0x0F` unsigned trailing sign nibble).
    UnsignedStandardF,
    /// Unsigned `COMP-6` BCD with no trailing sign nibble (`2 * byte_len` digit nibbles).
    UnsignedComp6NoSignNibble,
}

/// Storage codec classification for inline fixed-point leaf loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastDecimalLoadKind {
    /// Native-endian binary integer (`COMP-5` / native `BINARY`, `1`, `2`, `4`, or `8` bytes).
    BinaryNative {
        /// Storage byte width (`1`, `2`, `4`, or `8`).
        byte_width: u8,
        /// Signed vs unsigned extension.
        sign: Signedness,
    },
    /// Packed BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`, `1..=19` bytes, `1..=37` digits).
    PackedBcd {
        /// Validated storage byte length (`1..=19`).
        byte_len: PackedByteLen,
        /// Declared `PICTURE` decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign nibble rule (`SignedStandard`, `UnsignedStandardF`, or `UnsignedComp6NoSignNibble`).
        sign_rule: PackedSignRule,
    },
    /// Unsigned unedited ASCII `USAGE DISPLAY` (`PIC 9(1..37)` without `BLANK WHEN ZERO`).
    UnsignedAsciiZoned {
        /// Storage byte length (`1..=37`, equal to `digits`).
        byte_len: u8,
    },
    /// Signed or EBCDIC unedited `USAGE DISPLAY` (`1..=37` digits without `BLANK WHEN ZERO`),
    /// covering leading/trailing overpunch and `SIGN IS LEADING/TRAILING SEPARATE CHARACTER`.
    ZonedDisplay {
        /// Declared `PICTURE` decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign representation (`Unsigned`, `EmbeddedLeading`, `EmbeddedTrailing`, `SeparateLeading`, `SeparateTrailing`).
        sign: NumericSignSpec,
        /// Active overpunch and character-set dialect (`AsciiGnu`, `Cobol85Standard`, `MicroFocus`, `EbcdicIbm`).
        dialect: OverpunchDialect,
    },
}

/// Storage codec classification for inline fixed-point destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FastDecimalStoreKind {
    /// Native-endian binary integer (`COMP-5` / native `BINARY`, `1`, `2`, `4`, or `8` bytes).
    BinaryNative {
        /// Storage byte width (`1`, `2`, `4`, or `8`).
        byte_width: u8,
        /// Signed vs unsigned storage.
        sign: Signedness,
        /// Declared `PICTURE` digit count (`1..=37`).
        digits: DigitCount,
        /// Hardware vs `PICTURE` truncation rule.
        trunc: TruncationPolicy,
    },
    /// Packed BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`, `1..=19` bytes, `1..=37` digits).
    PackedBcd {
        /// Validated storage byte length (`1..=19`).
        byte_len: PackedByteLen,
        /// Declared `PICTURE` decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign nibble rule.
        sign_rule: PackedSignRule,
    },
    /// Unsigned unedited ASCII `USAGE DISPLAY` (`PIC 9(1..37)` without `BLANK WHEN ZERO`).
    UnsignedAsciiZoned {
        /// Storage byte length (`1..=37`).
        byte_len: u8,
        /// Declared `PICTURE` decimal digit count (`1..=37`).
        digits: DigitCount,
    },
    /// Signed or EBCDIC unedited `USAGE DISPLAY` (`1..=37` digits without `BLANK WHEN ZERO`),
    /// covering leading/trailing overpunch and `SIGN IS LEADING/TRAILING SEPARATE CHARACTER`.
    ZonedDisplay {
        /// Declared `PICTURE` decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign representation (`Unsigned`, `EmbeddedLeading`, `EmbeddedTrailing`, `SeparateLeading`, `SeparateTrailing`).
        sign: NumericSignSpec,
        /// Active overpunch and character-set dialect (`AsciiGnu`, `Cobol85Standard`, `MicroFocus`, `EbcdicIbm`).
        dialect: OverpunchDialect,
    },
}

/// Addition vs subtraction selector inside [`FastDecimalExpr::AddSub`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddSubKind {
    /// Algebraic addition (`lhs + rhs`).
    Add,
    /// Algebraic subtraction (`lhs - rhs`).
    Sub,
}

/// Compile-time scale-alignment descriptor for `Add`, `Sub`, and relational comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScaleAlignPlan {
    /// Common aligned scale (`max(lhs_scale, rhs_scale)` in `-75..=75`).
    pub aligned_scale: i16,
    /// Power-of-10 exponent (`0..=74`) multiplying `lhs`.
    pub lhs_scale_up: u8,
    /// Power-of-10 exponent (`0..=74`) multiplying `rhs`.
    pub rhs_scale_up: u8,
    /// Worst-case decimal digits after alignment (plus optional `+1` carry for `Add`/`Sub`).
    pub max_digits: u8,
}

/// Verified fixed-point decimal expression tree (division-free interior; division handled at top-level [`FastDecimalRhs::TopDiv`]).
#[derive(Debug, Clone)]
pub enum FastDecimalExpr<'a> {
    /// Scaled `i128` constant (`mantissa * 10^(-scale)`).
    Const {
        /// Signed unscaled mantissa (`|mantissa| <= i128::MAX`).
        mantissa: i128,
        /// Decimal scale (`-75..=75`).
        scale: i16,
        /// Exact decimal digit count of `|mantissa|` (`>= 1`).
        max_digits: u8,
    },
    /// Typed leaf load (`BinaryNative`, `PackedBcd`, or `UnsignedAsciiZoned`).
    Load {
        /// Source [`HirPlace`].
        place: &'a HirPlace,
        /// Codec load classification.
        kind: FastDecimalLoadKind,
        /// Declared decimal scale (`-38..=38`).
        scale: i16,
        /// Worst-case decimal digits (`1..=37`).
        max_digits: u8,
    },
    /// Unary negation (`0 - inner`).
    Neg {
        /// Negated operand.
        inner: Box<Self>,
        /// Preserved decimal scale.
        scale: i16,
        /// Preserved worst-case decimal digits.
        max_digits: u8,
    },
    /// Scale-aligned addition or subtraction.
    AddSub {
        /// `Add` vs `Sub`.
        kind: AddSubKind,
        /// Left operand.
        lhs: Box<Self>,
        /// Right operand.
        rhs: Box<Self>,
        /// Scale alignment plan.
        align: ScaleAlignPlan,
    },
    /// Exact fixed-point multiplication (`scale = lhs.scale + rhs.scale`, `max_digits = lhs.max_digits + rhs.max_digits`).
    Mul {
        /// Left operand.
        lhs: Box<Self>,
        /// Right operand.
        rhs: Box<Self>,
        /// Summed decimal scale (`-75..=75`).
        scale: i16,
        /// Summed worst-case decimal digits (`<= 75`).
        max_digits: u8,
    },
    /// Unscaled integer `FUNCTION MOD` or `FUNCTION REM` (`scale == 0`).
    IntModRem {
        /// Floored (`MOD`) vs truncating (`REM`) semantics.
        semantics: ModuloSemantics,
        /// Unscaled dividend (`<= 18` digits).
        dividend: Box<Self>,
        /// Unscaled divisor (`<= 18` digits).
        divisor: Box<Self>,
        /// Worst-case remainder digits (`<= 18`).
        max_digits: u8,
    },
}

/// Right-hand evaluation shape for [`FastDecimalArithPlan`].
#[derive(Debug, Clone)]
pub enum FastDecimalRhs<'a> {
    /// Division-free scaled expression rescaled/rounded to `dst_scale`.
    Expr {
        /// Scaled fixed-point expression tree.
        expr: FastDecimalExpr<'a>,
        /// Evaluation SSA width (`Bits64`, `Bits128`, or `Bits256`).
        eval_width: FastNumericWidth,
    },
    /// Top-level `DIVIDE dividend BY divisor` scaled directly to `dst_scale` before quotient/remainder rounding.
    TopDiv {
        /// Numerator expression.
        dividend: FastDecimalExpr<'a>,
        /// Denominator expression.
        divisor: FastDecimalExpr<'a>,
        /// Scale exponent `dst_scale - dividend.scale + divisor.scale` (`-74..=74`).
        scale_shift: i16,
        /// Evaluation SSA width (`Bits64`, `Bits128`, or `Bits256`).
        eval_width: FastNumericWidth,
    },
}

/// Operational sign rule when storing a zero magnitude into a signed `USAGE DISPLAY` (`ZonedDisplay`) field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZonedZeroSignPolicy {
    /// `MOVE`: any zero stored magnitude (`mag_store == 0`) encodes positive zero (`+0`).
    MovePositiveZero,
    /// `AssignArith`: high-order modulo truncation of a negative rescaled value encodes negative zero (`-0`).
    ArithModuloNegZero,
    /// Unrounded in-place `ADD`/`SUBTRACT`: applies [`Self::ArithModuloNegZero`] and preserves `-0` when `dst` already held `-0`.
    ArithPreserveExistingNegZero,
}

/// Complete inline fixed-point arithmetic or `MOVE` plan.
#[derive(Debug, Clone)]
pub struct FastDecimalArithPlan<'a> {
    /// Destination [`HirPlace`].
    pub dst_place: &'a HirPlace,
    /// Destination codec classification.
    pub dst_kind: FastDecimalStoreKind,
    /// Destination scale (`-38..=38`).
    pub dst_scale: i16,
    /// Target rounding mode (all 8 ISO 2023 [`HirRounding`] modes supported).
    pub rounding: HirRounding,
    /// Operational sign policy when a signed `ZonedDisplay` store yields zero magnitude.
    pub zero_sign_policy: ZonedZeroSignPolicy,
    /// Right-hand expression or top-level division plan.
    pub rhs: FastDecimalRhs<'a>,
}

/// Complete inline fixed-point relational comparison plan.
#[derive(Debug, Clone)]
pub struct FastDecimalCmpPlan<'a> {
    /// Left operand expression.
    pub lhs: FastDecimalExpr<'a>,
    /// Right operand expression.
    pub rhs: FastDecimalExpr<'a>,
    /// Scale alignment plan (`carry_digits = 0`).
    pub align: ScaleAlignPlan,
    /// Evaluation SSA width (`Bits64`, `Bits128`, or `Bits256`).
    pub eval_width: FastNumericWidth,
}

/// Entry-block `alloca` slot hoisting a non-aliased scalar `COMP-3` / `ZonedDecimal` item across a pure `PERFORM` loop.
#[derive(Clone, Copy)]
pub(crate) struct HoistedLoopDecimalSlot<'ctx, 'b> {
    /// Entry-block `!llvm.ptr` (`alloca i64` or `alloca i128`) holding the unpacked signed integer value.
    pub(crate) val_slot: Value<'ctx, 'b>,
    /// Entry-block `!llvm.ptr` (`alloca i1`) holding the physical negative sign bit (preserving `-0` on signed `ZonedDisplay`).
    pub(crate) neg_slot: Value<'ctx, 'b>,
    /// Entry-block `!llvm.ptr` (`alloca i1`) tracking whether at least one store executed inside the loop.
    pub(crate) dirty_slot: Value<'ctx, 'b>,
    /// Width of `val_slot` (`Bits64` or `Bits128`).
    pub(crate) width: FastNumericWidth,
    /// Declared decimal scale of the hoisted item.
    pub(crate) scale: i16,
}

/// Cached signed unpacked SSA integer for a non-aliased scalar `DataItemId` within a single basic block.
#[derive(Clone, Copy)]
pub(crate) struct CachedFastDecimal<'ctx, 'b> {
    /// Signed unpacked integer SSA value (`i64` for `Bits64`, `i128` for `Bits128`).
    pub(crate) signed_val: Value<'ctx, 'b>,
    /// Width of `signed_val` (`Bits64` or `Bits128`).
    pub(crate) width: FastNumericWidth,
    /// Exact decimal scale of `signed_val`.
    pub(crate) scale: i16,
}

/// Per-basic-block SSA register cache (`LastStoredFastDecimal`) forwarding unpacked values across adjacent statements.
#[derive(Default)]
pub(crate) struct FastDecimalBlockCache<'ctx, 'b> {
    /// Map from non-aliased scalar `DataItemId` to its live unpacked SSA register in the current block.
    entries: BTreeMap<DataItemId, CachedFastDecimal<'ctx, 'b>>,
}

/// Controls whether the high nibble of the leading packed BCD byte is masked off (even digit count) or decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeadNibbleMode {
    /// Decode both the high `(b >> 4) * 10` and low `(b & 0x0F)` nibbles.
    KeepBothNibbles,
    /// Mask off the unused leading pad nibble and keep only `(b & 0x0F)`.
    MaskHighNibble,
}

/// Source pointer and BCD layout parameters for `COMP-3` / `PACKED-DECIMAL` / `COMP-6` unpacking.
struct PackedBcdUnpackSpec<'ctx, 'b> {
    /// Source storage pointer (`!llvm.ptr`).
    ptr: Value<'ctx, 'b>,
    /// Packed storage byte length (`1..=19`).
    byte_len: PackedByteLen,
    /// Declared decimal digit count (`1..=37`).
    digits: DigitCount,
    /// Sign nibble convention (`SignedStandard`, `UnsignedStandardF`, or `UnsignedComp6NoSignNibble`).
    sign_rule: PackedSignRule,
}

/// Base pointer, byte offset, leading-nibble mode, and output width for `emit_load_and_decode_bcd_pair`.
struct BcdPairLoadSpec<'ctx, 'b> {
    /// Base pointer (`!llvm.ptr`).
    ptr: Value<'ctx, 'b>,
    /// Zero-based byte offset.
    idx: usize,
    /// Whether to mask the high nibble (`MaskHighNibble`) or decode both nibbles (`KeepBothNibbles`).
    mode: LeadNibbleMode,
    /// Target `FastNumericWidth`.
    out_w: FastNumericWidth,
}

/// Contiguous plain-digit byte window and target width for `append_plain_zoned_limbs_simd`.
struct PlainZonedWindowSpec<'ctx, 'b> {
    /// Base storage pointer (`!llvm.ptr`).
    ptr: Value<'ctx, 'b>,
    /// Zero-based starting byte offset.
    start_off: usize,
    /// Number of contiguous plain-digit bytes.
    count: usize,
    /// Target `FastNumericWidth`.
    out_w: FastNumericWidth,
}

/// Extracted digit nibbles, sign flag, BCD sign rule, and destination pointer for `emit_pack_nibbles_to_comp3`.
struct Comp3PackSpec<'a, 'ctx, 'b> {
    /// Extracted `0..=9` `i8` nibbles from most-significant to least-significant.
    nibbles_msb: &'a [Value<'ctx, 'b>],
    /// Normalized `i1` negative sign flag (`false` when value is `0`).
    is_neg: Value<'ctx, 'b>,
    /// BCD sign convention (`SignedStandard`, `UnsignedStandardF`, or `UnsignedComp6NoSignNibble`).
    sign_rule: PackedSignRule,
    /// Destination storage pointer (`!llvm.ptr`).
    dst_ptr: Value<'ctx, 'b>,
}

/// Sign-bearing byte location, dialect, and output width for `emit_decode_overpunch_limb`.
struct OverpunchLimbDecodeSpec<'ctx, 'b> {
    /// Base storage pointer (`!llvm.ptr`).
    ptr: Value<'ctx, 'b>,
    /// Zero-based byte offset of the sign-bearing digit.
    byte_idx: usize,
    /// Active `OverpunchDialect`.
    dialect: OverpunchDialect,
    /// Target `FastNumericWidth`.
    out_w: FastNumericWidth,
}

/// Source pointer and zoned layout parameters for `USAGE DISPLAY` (`ZonedDisplay`) unpacking.
struct ZonedDisplayUnpackSpec<'ctx, 'b> {
    /// Source storage pointer (`!llvm.ptr`).
    ptr: Value<'ctx, 'b>,
    /// Declared decimal digit count (`1..=37`).
    digits: DigitCount,
    /// Sign placement and representation.
    sign: NumericSignSpec,
    /// Active `OverpunchDialect`.
    dialect: OverpunchDialect,
}

/// Extracted digit nibbles, physical sign flag, zoned layout, and destination buffer for `emit_pack_nibbles_to_zoned_display`.
struct ZonedDisplayPackSpec<'a, 'ctx, 'b> {
    /// Extracted `0..=9` `i8` nibbles ordered most-significant to least-significant (`len >= 1`).
    nibbles_msb: &'a [Value<'ctx, 'b>],
    /// Physical `i1` negative sign flag.
    pack_neg: Value<'ctx, 'b>,
    /// Sign placement and mode.
    sign: NumericSignSpec,
    /// Active `OverpunchDialect`.
    dialect: OverpunchDialect,
    /// Destination storage pointer (`!llvm.ptr`).
    dst_ptr: Value<'ctx, 'b>,
}

/// Leaf load parameters for `eval_fast_decimal_load_expr`.
struct FastDecimalLoadExprReq<'a> {
    /// Source `HirPlace`.
    place: &'a HirPlace,
    /// Storage codec classification.
    kind: FastDecimalLoadKind,
    /// Declared decimal scale.
    scale: i16,
    /// Target SSA `FastNumericWidth`.
    target_width: FastNumericWidth,
}

/// Scale-aligned addition/subtraction parameters for `eval_fast_decimal_add_sub_expr`.
struct FastDecimalAddSubExprReq<'r, 'p> {
    /// `Add` vs `Sub` selector.
    kind: AddSubKind,
    /// Left operand expression.
    lhs: &'r FastDecimalExpr<'p>,
    /// Right operand expression.
    rhs: &'r FastDecimalExpr<'p>,
    /// Compile-time scale alignment plan.
    align: ScaleAlignPlan,
    /// Target SSA `FastNumericWidth`.
    target_width: FastNumericWidth,
}

/// Integer modulo/remainder parameters for `eval_fast_decimal_mod_rem_expr`.
struct FastDecimalModRemExprReq<'r, 'p> {
    /// Floored (`MOD`) vs truncating (`REM`) semantics.
    semantics: ModuloSemantics,
    /// Unscaled dividend expression.
    dividend: &'r FastDecimalExpr<'p>,
    /// Unscaled divisor expression.
    divisor: &'r FastDecimalExpr<'p>,
    /// Target SSA `FastNumericWidth`.
    target_width: FastNumericWidth,
}

/// Unsigned quotient/remainder/divisor, algebraic sign, rounding mode, and width for `emit_apply_iso_rounding`.
struct IsoRoundingSpec<'ctx, 'b> {
    /// Unsigned unrounded quotient at `width`.
    q_mag: Value<'ctx, 'b>,
    /// Unsigned remainder (`0 <= r_mag < safe_den`) at `width`.
    r_mag: Value<'ctx, 'b>,
    /// Strictly positive unsigned divisor at `width`.
    safe_den: Value<'ctx, 'b>,
    /// Algebraic `i1` negative sign flag of the unrounded rational value.
    true_neg: Value<'ctx, 'b>,
    /// Target ISO `HirRounding` mode.
    rounding: HirRounding,
    /// Evaluation `FastNumericWidth`.
    width: FastNumericWidth,
}

/// Rounded unsigned magnitude, sign, exception predicates, and evaluation width produced by `eval_and_round_plan_rhs`.
struct EvaluatedPlanRhs<'ctx, 'b> {
    /// Rounded unsigned magnitude at `eval_w`.
    rounded_mag: Value<'ctx, 'b>,
    /// Algebraic `i1` negative sign flag.
    true_neg: Value<'ctx, 'b>,
    /// Division-by-zero `i1` indicator (`false` for non-division `Expr`).
    div_zero: Value<'ctx, 'b>,
    /// `PROHIBITED` rounding `i1` remainder error indicator.
    proh_err: Value<'ctx, 'b>,
    /// Evaluation `FastNumericWidth`.
    eval_w: FastNumericWidth,
}

/// Parameters for rescaling down an unsigned expression magnitude by `10^drop` with ISO rounding.
struct RescaleDownMagReq<'ctx, 'b> {
    /// Unsigned expression magnitude at `width`.
    mag: Value<'ctx, 'b>,
    /// Algebraic `i1` negative sign flag.
    is_neg: Value<'ctx, 'b>,
    /// `i1` `false` constant.
    false_i1: Value<'ctx, 'b>,
    /// Positive power-of-10 drop exponent.
    drop: u8,
    /// Target ISO `HirRounding` mode.
    rounding: HirRounding,
    /// Evaluation `FastNumericWidth`.
    width: FastNumericWidth,
}

/// Non-division expression evaluation and rescaling request for `eval_and_round_expr_rhs`.
struct ScaledExprRhsReq<'r, 'p> {
    /// Division-free fixed-point expression tree.
    expr: &'r FastDecimalExpr<'p>,
    /// Evaluation `FastNumericWidth`.
    eval_width: FastNumericWidth,
    /// Destination decimal scale.
    dst_scale: i16,
    /// Target ISO `HirRounding` mode.
    rounding: HirRounding,
}

/// Top-level scaled division request for `eval_and_round_top_div_rhs`.
struct TopDivRhsReq<'r, 'p> {
    /// Numerator expression.
    dividend: &'r FastDecimalExpr<'p>,
    /// Denominator expression.
    divisor: &'r FastDecimalExpr<'p>,
    /// Scale shift exponent (`dst_scale - dividend.scale + divisor.scale`).
    scale_shift: i16,
    /// Evaluation `FastNumericWidth`.
    eval_width: FastNumericWidth,
    /// Target ISO `HirRounding` mode.
    rounding: HirRounding,
}

/// Rounded value, effective sign, widths, and hardware bounds for `check_and_wrap_full_binary_store`.
struct FullBinaryWrapSpec<'ctx, 'b> {
    /// Unsigned rounded magnitude at `eval_w`.
    rounded_mag: Value<'ctx, 'b>,
    /// Effective `i1` negative sign flag (`false` when unsigned destination strips sign).
    eff_neg: Value<'ctx, 'b>,
    /// Evaluation `FastNumericWidth`.
    eval_w: FastNumericWidth,
    /// Storage `FastNumericWidth`.
    store_w: FastNumericWidth,
    /// Native storage byte width (`1`, `2`, `4`, or `8`).
    byte_width: u8,
    /// Hardware `Signedness`.
    sign: Signedness,
}

/// Pre-wrap rounded magnitude, sign, and evaluation width for destination capacity/wrapping checks.
struct PreWrapRoundedVal<'ctx, 'b> {
    /// Unsigned rounded magnitude at `eval_w`.
    rounded_mag: Value<'ctx, 'b>,
    /// Algebraic `i1` negative sign flag before unsigned destination stripping.
    true_neg: Value<'ctx, 'b>,
    /// Evaluation `FastNumericWidth`.
    eval_w: FastNumericWidth,
}

/// Arithmetic plan, pre-wrap rounded value, algebraic sign, and destination pointer for `emit_resolve_store_pack_neg`.
struct StorePackNegReq<'a, 'p, 'ctx, 'b> {
    /// Active `FastDecimalArithPlan`.
    plan: &'a FastDecimalArithPlan<'p>,
    /// Pre-wrap unsigned rounded magnitude, algebraic sign, and evaluation width.
    pre_wrap: PreWrapRoundedVal<'ctx, 'b>,
    /// Post-wrap algebraic negative flag (`true_neg && mag_store != 0`).
    alg_neg: Value<'ctx, 'b>,
    /// Destination byte pointer (`!llvm.ptr`).
    dst_ptr: Value<'ctx, 'b>,
}

/// Wrapped value triple and destination descriptor for `emit_store_or_hoist_fast_decimal_value`.
struct FastDecimalStoreReq<'a, 'ctx, 'b> {
    /// Unsigned wrapped magnitude at `dst_kind.stored_width()`.
    mag_store: Value<'ctx, 'b>,
    /// Physical `i1` negative sign flag.
    pack_neg: Value<'ctx, 'b>,
    /// Signed integer value at `dst_kind.stored_width()`.
    signed_store: Value<'ctx, 'b>,
    /// Destination `HirPlace`.
    dst_place: &'a HirPlace,
    /// Destination `FastDecimalStoreKind`.
    dst_kind: FastDecimalStoreKind,
    /// Destination byte pointer (`!llvm.ptr`).
    dst_ptr: Value<'ctx, 'b>,
}

/// Plan, `SIZE ERROR` handlers, span, and non-aliased set for `emit_fast_decimal_arith`.
pub(crate) struct FastDecimalArithEmitSpec<'a, 'p> {
    /// Verified `FastDecimalArithPlan`.
    pub(crate) plan: &'a FastDecimalArithPlan<'p>,
    /// `(on_size_error, not_on_size_error)` statement slices.
    pub(crate) se_handlers: (&'a [HirStmt], &'a [HirStmt]),
    /// Statement source span.
    pub(crate) span: SourceSpan,
    /// Non-aliased scalar `DataItemId`s eligible for `bb_cache`.
    pub(crate) non_aliased: &'a BTreeSet<DataItemId>,
}

/// Pre-evaluated store payload and exception predicates for guarded (`SIZE ERROR` / `TopDiv`) decimal emission.
struct GuardedDecimalStoreCtx<'r, 'a, 'p, 'ctx, 'b> {
    /// Emission spec carrying `plan`, `se_handlers`, `span`, and `non_aliased`.
    spec: &'r FastDecimalArithEmitSpec<'a, 'p>,
    /// Store request (`mag_store`, `pack_neg`, `signed_store`, `dst_place`, `dst_kind`, `dst_ptr`).
    store_req: FastDecimalStoreReq<'p, 'ctx, 'b>,
    /// Combined `i1` guard condition triggering the `then` (error/no-store) region.
    guard_cond: Value<'ctx, 'b>,
    /// Division-by-zero `i1` predicate.
    div_zero: Value<'ctx, 'b>,
    /// `PROHIBITED` rounding `i1` predicate.
    proh_err: Value<'ctx, 'b>,
    /// Whether explicit `ON SIZE ERROR` / `NOT ON SIZE ERROR` handlers are present.
    has_se: bool,
}

/// Canonical deduplication key for module-private outlined wide-decimal (`19..=37`-digit) helper functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum OutlinedDecimalHelperKey {
    /// Outlined `COMP-3` / `PACKED-DECIMAL` / `COMP-6` unpack helper `(!llvm.ptr) -> i{64|128}`.
    UnpackPackedBcd {
        /// Packed storage byte length (`1..=19`).
        byte_len: PackedByteLen,
        /// Declared decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign nibble rule.
        sign_rule: PackedSignRule,
    },
    /// Outlined `COMP-3` / `PACKED-DECIMAL` / `COMP-6` pack helper `(i{64|128}, i1, !llvm.ptr) -> ()`.
    PackPackedBcd {
        /// Declared decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign nibble rule.
        sign_rule: PackedSignRule,
    },
    /// Outlined unsigned ASCII zoned unpack helper `(!llvm.ptr) -> i{64|128}`.
    UnpackUnsignedAsciiZoned {
        /// Storage byte length (`1..=37`).
        byte_len: u8,
    },
    /// Outlined unsigned ASCII zoned pack helper `(i{64|128}, !llvm.ptr) -> ()`.
    PackUnsignedAsciiZoned {
        /// Declared decimal digit count (`1..=37`).
        digits: DigitCount,
    },
    /// Outlined signed or EBCDIC `ZonedDisplay` unpack helper `(!llvm.ptr) -> (i{64|128}, i1)`.
    UnpackZonedDisplay {
        /// Declared decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign placement and representation.
        sign: NumericSignSpec,
        /// Active overpunch dialect.
        dialect: OverpunchDialect,
    },
    /// Outlined signed or EBCDIC `ZonedDisplay` pack helper `(i{64|128}, i1, !llvm.ptr) -> ()`.
    PackZonedDisplay {
        /// Declared decimal digit count (`1..=37`).
        digits: DigitCount,
        /// Sign placement and representation.
        sign: NumericSignSpec,
        /// Active overpunch dialect.
        dialect: OverpunchDialect,
    },
    /// Outlined `10^exp` scaled division and ISO `ROUNDED` helper `(i{128|256}, i1) -> (i{128|256}, i1)`.
    UdivRemPow10Rounded {
        /// Evaluation integer width (`Bits128` or `Bits256`).
        width: FastNumericWidth,
        /// Power-of-10 divisor exponent (`1..=74`).
        exp: u8,
        /// ISO rounding mode.
        rounding: HirRounding,
    },
    /// Outlined `u128 % 10^exp` high-order modulo-wrapping helper `(i128) -> i128`.
    UremPow10U128 {
        /// Power-of-10 modulus exponent (`1..=37`).
        exp: u8,
    },
    /// Outlined top-level unsigned division + ISO `ROUNDED` helper `(i{128|256}, i{128|256}, i1) -> (i{128|256}, i1)`.
    TopDivRemRounded {
        /// Evaluation integer width (`Bits128` or `Bits256`).
        width: FastNumericWidth,
        /// ISO rounding mode.
        rounding: HirRounding,
    },
}

/// Unpacked source value, scale delta, compiled template, and destination buffer for `emit_inline_fast_numeric_edited_move`.
pub(crate) struct FastNumericEditedMoveReq<'a, 'ctx, 'b> {
    /// Signed `i64` unpacked source value.
    pub(crate) src_val: Value<'ctx, 'b>,
    /// `i32::from(dst_scale) - i32::from(src_scale)`.
    pub(crate) scale_diff: i32,
    /// Eligible `FastNumericEditTemplate`.
    pub(crate) tpl: &'a FastNumericEditTemplate,
    /// Destination byte buffer pointer (`!llvm.ptr`).
    pub(crate) dst_ptr: Value<'ctx, 'b>,
}

/// Pre-computed digit nibbles, effective sign, and byte constants for inline numeric-edited formatting.
struct NumericEditSsaEnv<'a, 'ctx, 'b> {
    /// Compiled `FastNumericEditTemplate`.
    tpl: &'a FastNumericEditTemplate,
    /// Extracted `0..=9` `i8` nibbles ordered most-significant to least-significant.
    nibs: Vec<Value<'ctx, 'b>>,
    /// Effective `i1` negative sign flag (`false` when unsigned or fitted magnitude is `0`).
    is_neg: Value<'ctx, 'b>,
    /// `i1` `false` constant.
    false_i1: Value<'ctx, 'b>,
    /// `i1` `true` constant.
    true_i1: Value<'ctx, 'b>,
    /// `i8` `0` constant.
    z8: Value<'ctx, 'b>,
    /// `i8` `'0'` (`0x30`) constant.
    asc0: Value<'ctx, 'b>,
    /// `i8` `' '` (`0x20`) constant.
    space_c: Value<'ctx, 'b>,
    /// `i8` `'+'` (`0x2B`) constant.
    plus_c: Value<'ctx, 'b>,
    /// `i8` `'-'` (`0x2D`) constant.
    minus_c: Value<'ctx, 'b>,
    /// `i8` zero-suppression fill character (`' '` or `'*'`).
    fill_c: Value<'ctx, 'b>,
}

/// Mutable byte and significance accumulator while scanning `FastEditSlotOp` instructions.
struct NumericEditScanState<'ctx, 'b> {
    /// Synthesized output byte SSA values.
    out_bytes: Vec<Value<'ctx, 'b>>,
    /// `(out_byte_index, significance_started_after_slot)` pairs for floating symbol prefix positions.
    float_positions: Vec<(usize, Value<'ctx, 'b>)>,
    /// Dynamic `i1` flag indicating whether significance has started.
    started: Value<'ctx, 'b>,
    /// Whether any `ZeroSuppress` or floating slot has been encountered.
    seen_sup_or_float: bool,
    /// Whether scanning is currently inside the floating prefix.
    in_float_prefix: bool,
    /// Next index into `env.nibs`.
    dig_idx: usize,
}
