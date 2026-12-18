//! Strongly-typed fixed-point decimal IR planner, inline `COMP-3` / `ZonedDecimal` codecs,
//! `Bits64` / `Bits128` / `Bits256` scaled `ROUNDED` arithmetic, and basic-block SSA register cache.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    DataItemId, DecimalOutlineDigitThreshold, DigitCount, LevelNumber, OptimizationLevel,
    PackedByteLen, Result, SourceSpan,
};
use coblang_decimal::{OverpunchDialect, Uint256};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, HirBinOp, HirConstValue, HirDecimalSign, HirExpr,
    HirFigurative, HirInternalCharset, HirM12Arg, HirM12Callee, HirM12FunctionCall,
    HirParamLengthMode, HirPlace, HirProgram, HirProgramFormatting, HirRelOp, HirRounding,
    HirSignConvention, HirStmt, HirStorageSection, HirType, NumericSignSpec, Signedness,
    TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pic::{
    FastEditSlotOp, FastFloatSymbol, FastNumericEditTemplate, HardDigitPresence, SuppressFillKind,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, func, llvm, scf};
use melior::ir::attribute::{
    DenseI32ArrayAttribute, IntegerAttribute, StringAttribute, TypeAttribute,
};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::{FunctionType, IntegerType};
use melior::ir::{
    Attribute, Block, Identifier, Location, Region, RegionLike, Type, Value, ValueLike,
};

use crate::lower_from_hir::{
    FastIntModRemSpec, ModuleLowerState, ProgramLowerCtx, append_val, emit_fast_int_mod_rem,
    emit_i64, finish_ok, keep_ok, keep_unit, lower_place_view_ok, lower_stmt_slice_ok,
};
use crate::ops::llvm_ptr_type;
use crate::opt_fastpath::{FastIntWidth, ModuloSemantics, hardware_bounds, pow10_i128};

/// Policy controlling inline vs. module-outlined MLIR emission for wide `19..=37`-digit fixed-point operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FastDecimalLoweringPolicy {
    /// Active compiler [`OptimizationLevel`].
    pub opt_level: OptimizationLevel,
    /// Digit threshold (`1..=38`) at or above which codecs and wide `div_rem_pow10_rounded` helpers are outlined.
    pub outline_threshold: DecimalOutlineDigitThreshold,
}

impl FastDecimalLoweringPolicy {
    /// Constructs the default [`FastDecimalLoweringPolicy`] for `opt_level`
    /// (`38` = fully inline at `-O3`; `19` = outline `19..=37`-digit helpers at `-O0..=-O2`/`-Os`/`-Oz`).
    ///
    /// # Arguments
    ///
    /// * `opt_level` - Active [`OptimizationLevel`].
    #[must_use]
    pub const fn for_opt_level(opt_level: OptimizationLevel) -> Self {
        Self {
            opt_level,
            outline_threshold: DecimalOutlineDigitThreshold::default_for_opt_level(opt_level),
        }
    }

    /// Constructs an explicit [`FastDecimalLoweringPolicy`] with a custom `outline_threshold`.
    ///
    /// # Arguments
    ///
    /// * `opt_level` - Active [`OptimizationLevel`].
    /// * `outline_threshold` - Validated [`DecimalOutlineDigitThreshold`].
    #[must_use]
    pub const fn with_threshold(
        opt_level: OptimizationLevel,
        outline_threshold: DecimalOutlineDigitThreshold,
    ) -> Self {
        Self {
            opt_level,
            outline_threshold,
        }
    }

    /// Returns `true` when an arithmetic/division operation of `digits` decimal digits should be outlined.
    ///
    /// # Arguments
    ///
    /// * `digits` - Declared or evaluated decimal digit count (`1..=75`).
    #[must_use]
    pub const fn should_outline_digits(self, digits: u8) -> bool {
        !matches!(self.opt_level, OptimizationLevel::O3) && digits >= self.outline_threshold.get()
    }

    /// Returns `true` when a multi-byte `PackedBcd` / `ZonedDisplay` unpack or pack codec of `digits`
    /// decimal digits should be outlined into a shared module-private helper (`>= 8` digits at `-O0..=-O2`/`-Os`/`-Oz`).
    ///
    /// # Arguments
    ///
    /// * `digits` - Declared storage `PICTURE` digit count (`1..=37`).
    #[must_use]
    pub const fn should_outline_codec_digits(self, digits: u8) -> bool {
        let thresh = if self.outline_threshold.get() < 8 {
            self.outline_threshold.get()
        } else {
            8
        };
        !matches!(self.opt_level, OptimizationLevel::O3) && digits >= thresh
    }

    /// Returns `true` when synthesized outlined helpers carry the LLVM `noinline` attribute
    /// (active across `-O0..=-O2`/`-Os`/`-Oz` to prevent `LastCallToStaticBonus` re-inlining bloat; disabled at `-O3`).
    #[must_use]
    pub const fn mark_helpers_noinline(self) -> bool {
        !matches!(self.opt_level, OptimizationLevel::O3)
    }
}

impl Default for FastDecimalLoweringPolicy {
    /// Returns the default `-O2` outlining policy (`threshold = 19`).
    fn default() -> Self {
        Self::for_opt_level(OptimizationLevel::O2)
    }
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

impl FastNumericWidth {
    /// Selects the narrowest [`FastNumericWidth`] guaranteed to hold `max_digits` signed decimal digits without overflow.
    ///
    /// # Arguments
    ///
    /// * `max_digits` - Worst-case decimal digit count (`0..=75`).
    #[must_use]
    pub const fn from_max_digits(max_digits: u8) -> Option<Self> {
        match max_digits {
            0..=18 => Some(Self::Bits64),
            19..=37 => Some(Self::Bits128),
            38..=75 => Some(Self::Bits256),
            _ => None,
        }
    }

    /// Returns the bit width (`64`, `128`, or `256`) of this [`FastNumericWidth`].
    #[must_use]
    pub const fn bit_width(self) -> u32 {
        match self {
            Self::Bits64 => 64,
            Self::Bits128 => 128,
            Self::Bits256 => 256,
        }
    }

    /// Returns the maximum decimal digits representable without signed overflow in `self`.
    #[must_use]
    pub const fn max_safe_digits(self) -> u8 {
        match self {
            Self::Bits64 => 18,
            Self::Bits128 => 37,
            Self::Bits256 => 75,
        }
    }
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

impl PackedSignRule {
    /// Returns `true` when `self` retains negative signs (`SignedStandard`).
    #[must_use]
    pub const fn is_signed(self) -> bool {
        matches!(self, Self::SignedStandard)
    }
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

impl FastDecimalStoreKind {
    /// Returns the destination signedness (`Signed` vs `Unsigned`).
    #[must_use]
    pub const fn signedness(self) -> Signedness {
        match self {
            Self::BinaryNative { sign, .. } => sign,
            Self::PackedBcd { sign_rule, .. } => {
                if sign_rule.is_signed() {
                    Signedness::Signed
                } else {
                    Signedness::Unsigned
                }
            }
            Self::UnsignedAsciiZoned { .. }
            | Self::ZonedDisplay {
                sign: NumericSignSpec::Unsigned,
                ..
            } => Signedness::Unsigned,
            Self::ZonedDisplay { .. } => Signedness::Signed,
        }
    }

    /// Returns the storage width (`Bits64` or `Bits128`) sufficient to hold any valid value stored in `self`.
    #[must_use]
    pub const fn stored_width(self) -> FastNumericWidth {
        match self {
            Self::BinaryNative {
                byte_width: 8,
                sign: Signedness::Unsigned,
                ..
            } => FastNumericWidth::Bits128,
            Self::BinaryNative { .. } => FastNumericWidth::Bits64,
            Self::PackedBcd { digits, .. }
            | Self::UnsignedAsciiZoned { digits, .. }
            | Self::ZonedDisplay { digits, .. } => {
                if digits.get() <= 18 {
                    FastNumericWidth::Bits64
                } else {
                    FastNumericWidth::Bits128
                }
            }
        }
    }

    /// Converts this destination codec into its matching [`FastDecimalLoadKind`] and worst-case digit bound.
    #[must_use]
    pub const fn to_load_kind_and_digits(self) -> (FastDecimalLoadKind, u8) {
        match self {
            Self::BinaryNative {
                byte_width, sign, ..
            } => {
                let max_d = match (byte_width, sign) {
                    (1, _) => 3,
                    (2, _) => 5,
                    (4, _) => 10,
                    (_, Signedness::Signed) => 19,
                    (_, Signedness::Unsigned) => 20,
                };
                (
                    FastDecimalLoadKind::BinaryNative { byte_width, sign },
                    max_d,
                )
            }
            Self::PackedBcd {
                byte_len,
                digits,
                sign_rule,
            } => (
                FastDecimalLoadKind::PackedBcd {
                    byte_len,
                    digits,
                    sign_rule,
                },
                digits.get(),
            ),
            Self::UnsignedAsciiZoned { byte_len, digits } => (
                FastDecimalLoadKind::UnsignedAsciiZoned { byte_len },
                digits.get(),
            ),
            Self::ZonedDisplay {
                digits,
                sign,
                dialect,
            } => (
                FastDecimalLoadKind::ZonedDisplay {
                    digits,
                    sign,
                    dialect,
                },
                digits.get(),
            ),
        }
    }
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

impl ScaleAlignPlan {
    /// Computes the common scale alignment for `(l_scale, l_digits)` and `(r_scale, r_digits)`.
    ///
    /// # Arguments
    ///
    /// * `lhs_meta` - `(scale, max_digits)` of the left operand.
    /// * `rhs_meta` - `(scale, max_digits)` of the right operand.
    /// * `carry_digits` - Extra carry digits (`1` for `Add`/`Sub`, `0` for `Compare`).
    #[must_use]
    pub fn try_align(lhs_meta: (i16, u8), rhs_meta: (i16, u8), carry_digits: u8) -> Option<Self> {
        let (l_scale, l_digits) = lhs_meta;
        let (r_scale, r_digits) = rhs_meta;
        let aligned_scale = l_scale.max(r_scale);
        let lhs_scale_up = u8::try_from(i32::from(aligned_scale) - i32::from(l_scale)).ok()?;
        let rhs_scale_up = u8::try_from(i32::from(aligned_scale) - i32::from(r_scale)).ok()?;
        let l_aligned = l_digits.saturating_add(lhs_scale_up);
        let r_aligned = r_digits.saturating_add(rhs_scale_up);
        let max_digits = l_aligned.max(r_aligned).saturating_add(carry_digits);
        if max_digits > 75 || lhs_scale_up > 74 || rhs_scale_up > 74 {
            return None;
        }
        Some(Self {
            aligned_scale,
            lhs_scale_up,
            rhs_scale_up,
            max_digits,
        })
    }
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

impl FastDecimalExpr<'_> {
    /// Returns `(scale, max_digits)` for this expression node.
    #[must_use]
    pub const fn scale_and_digits(&self) -> (i16, u8) {
        match self {
            Self::Const {
                scale, max_digits, ..
            }
            | Self::Load {
                scale, max_digits, ..
            }
            | Self::Neg {
                scale, max_digits, ..
            }
            | Self::Mul {
                scale, max_digits, ..
            } => (*scale, *max_digits),
            Self::AddSub { align, .. } => (align.aligned_scale, align.max_digits),
            Self::IntModRem { max_digits, .. } => (0, *max_digits),
        }
    }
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

impl FastDecimalArithPlan<'_> {
    /// Overrides [`Self::zero_sign_policy`] for `AssignArith` vs `MOVE` lowering.
    ///
    /// # Arguments
    ///
    /// * `policy` - Operational sign policy for zero stored magnitudes on signed `ZonedDisplay` targets.
    #[must_use]
    pub const fn with_zero_sign_policy(mut self, policy: ZonedZeroSignPolicy) -> Self {
        self.zero_sign_policy = policy;
        self
    }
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

impl<'ctx, 'b> FastDecimalBlockCache<'ctx, 'b> {
    /// Creates an empty [`FastDecimalBlockCache`].
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Clears all cached SSA entries (on control-flow edges, calls, or potentially aliasing operations).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Removes any cached SSA value for `item`.
    ///
    /// # Arguments
    ///
    /// * `item` - Modified [`DataItemId`].
    pub(crate) fn remove(&mut self, item: DataItemId) {
        let _ignored = self.entries.remove(&item);
    }

    /// Inserts a live unpacked SSA register for `item`.
    ///
    /// # Arguments
    ///
    /// * `item` - Non-aliased scalar [`DataItemId`].
    /// * `entry` - Unpacked [`CachedFastDecimal`] SSA value and scale.
    pub(crate) fn insert(&mut self, item: DataItemId, entry: CachedFastDecimal<'ctx, 'b>) {
        let _ignored = self.entries.insert(item, entry);
    }

    /// Looks up a cached SSA value for `item` at `expected_scale`.
    ///
    /// # Arguments
    ///
    /// * `item` - Queried [`DataItemId`].
    /// * `expected_scale` - Expected decimal scale.
    #[must_use]
    pub(crate) fn get_matching(
        &self,
        item: DataItemId,
        expected_scale: i16,
    ) -> Option<CachedFastDecimal<'ctx, 'b>> {
        self.entries
            .get(&item)
            .copied()
            .filter(|e| e.scale == expected_scale)
    }
}

/// Computes the set of standalone `01`/`77` `WORKING-STORAGE`/`LOCAL-STORAGE` scalar items in `prog` that have zero `REDEFINES` or group aliasing.
///
/// # Arguments
///
/// * `prog` - Lowered [`HirProgram`].
#[must_use]
pub(crate) fn compute_non_aliased_fast_items(prog: &HirProgram) -> BTreeSet<DataItemId> {
    let mut redefined = BTreeSet::new();
    for it in &prog.data_items {
        if let Some(target_id) = it.redefines {
            let _ignored = redefined.insert(target_id);
        }
        for dim in &it.dimensions {
            if let Some(odo_id) = dim.depending_on {
                let _ignored = redefined.insert(odo_id);
            }
        }
    }
    let mut out = BTreeSet::new();
    for it in &prog.data_items {
        let is_standalone_scalar = it.parent.is_none()
            && it.children.is_empty()
            && matches!(
                it.level,
                LevelNumber::Hierarchy(1) | LevelNumber::Independent77
            )
            && matches!(
                it.section,
                HirStorageSection::WorkingStorage | HirStorageSection::LocalStorage
            )
            && it.dimensions.is_empty()
            && it.redefines.is_none()
            && !redefined.contains(&it.id);
        if is_standalone_scalar {
            let _ignored = out.insert(it.id);
        }
    }
    out
}

/// Returns `true` if `item` is an `ANY LENGTH` parameter or dynamic `PIC L` item whose byte length is runtime-variable.
///
/// # Arguments
///
/// * `item` - Candidate [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
fn is_dynamic_len_item(item: DataItemId, prog: &HirProgram) -> bool {
    prog.pic_l_depending.contains_key(&item)
        || prog
            .using_params
            .iter()
            .any(|p| p.item == item && p.length_mode == HirParamLengthMode::AnyLength)
}

/// Classifies `place` as a [`FastDecimalLoadKind`] returning `(kind, scale, max_digits)`.
///
/// # Arguments
///
/// * `place` - Source [`HirPlace`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub fn classify_fast_decimal_load(
    place: &HirPlace,
    prog: &HirProgram,
) -> Option<(FastDecimalLoadKind, i16, u8)> {
    if place.refmod.is_some() || is_dynamic_len_item(place.item, prog) {
        return None;
    }
    match &place.effective_ty {
        HirType::Index => {
            let is_4b = prog
                .data_items
                .get(place.item.as_u32() as usize)
                .is_some_and(|it| crate::storage_init::resolved_item_elem_byte_size(it) == 4);
            let (bw, max_d) = if is_4b { (4, 10) } else { (8, 19) };
            Some((
                FastDecimalLoadKind::BinaryNative {
                    byte_width: bw,
                    sign: Signedness::Signed,
                },
                0,
                max_d,
            ))
        }
        HirType::BinaryInt {
            byte_width,
            scale,
            sign,
            endian: BinaryEndianness::Native,
            ..
        } if matches!(*byte_width, 1 | 2 | 4 | 8) => {
            let max_d = match (*byte_width, *sign) {
                (1, _) => 3,
                (2, _) => 5,
                (4, _) => 10,
                (_, Signedness::Signed) => 19,
                (_, Signedness::Unsigned) => 20,
            };
            Some((
                FastDecimalLoadKind::BinaryNative {
                    byte_width: *byte_width,
                    sign: *sign,
                },
                scale.get(),
                max_d,
            ))
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } if digits.get() <= 37 => {
            let raw_bytes = match unsigned_comp6 {
                Comp6Mode::StandardComp3 => (digits.get() / 2) + 1,
                Comp6Mode::UnsignedComp6 => digits.get().div_ceil(2),
            };
            let sign_rule = match (unsigned_comp6, sign) {
                (Comp6Mode::UnsignedComp6, _) => PackedSignRule::UnsignedComp6NoSignNibble,
                (Comp6Mode::StandardComp3, Signedness::Signed) => PackedSignRule::SignedStandard,
                (Comp6Mode::StandardComp3, Signedness::Unsigned) => {
                    PackedSignRule::UnsignedStandardF
                }
            };
            PackedByteLen::try_new(raw_bytes).ok().map(|byte_len| {
                (
                    FastDecimalLoadKind::PackedBcd {
                        byte_len,
                        digits: *digits,
                        sign_rule,
                    },
                    scale.get(),
                    digits.get(),
                )
            })
        }
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        } if digits.get() <= 37 => {
            let kind = if *sign == NumericSignSpec::Unsigned
                && prog.formatting.internal_charset == HirInternalCharset::Ascii
            {
                FastDecimalLoadKind::UnsignedAsciiZoned {
                    byte_len: digits.get(),
                }
            } else {
                FastDecimalLoadKind::ZonedDisplay {
                    digits: *digits,
                    sign: *sign,
                    dialect: overpunch_dialect_for_formatting(prog.formatting),
                }
            };
            Some((kind, scale.get(), digits.get()))
        }
        _ => None,
    }
}

/// Maps [`HirProgramFormatting`] to the active [`OverpunchDialect`] matching `make_runtime_field_spec`.
///
/// # Arguments
///
/// * `fmt` - Program-level formatting conventions.
#[must_use]
pub const fn overpunch_dialect_for_formatting(fmt: HirProgramFormatting) -> OverpunchDialect {
    match fmt.sign_convention {
        HirSignConvention::AsciiGnu => OverpunchDialect::AsciiGnu,
        HirSignConvention::EbcdicOverpunch | HirSignConvention::IbmMainframe => {
            OverpunchDialect::Cobol85Standard
        }
        HirSignConvention::MicroFocus => OverpunchDialect::MicroFocus,
        HirSignConvention::EbcdicNative => OverpunchDialect::EbcdicIbm,
    }
}

/// Classifies `place` as a [`FastDecimalStoreKind`] returning `(kind, dst_scale, dst_digits)`.
///
/// # Arguments
///
/// * `place` - Destination [`HirPlace`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub fn classify_fast_decimal_store(
    place: &HirPlace,
    prog: &HirProgram,
) -> Option<(FastDecimalStoreKind, i16, u8)> {
    if place.refmod.is_some() || is_dynamic_len_item(place.item, prog) {
        return None;
    }
    match &place.effective_ty {
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            endian: BinaryEndianness::Native,
            trunc,
        } if matches!(*byte_width, 1 | 2 | 4 | 8) && digits.get() <= 37 => Some((
            FastDecimalStoreKind::BinaryNative {
                byte_width: *byte_width,
                sign: *sign,
                digits: *digits,
                trunc: *trunc,
            },
            scale.get(),
            digits.get(),
        )),
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } if digits.get() <= 37 => {
            let raw_bytes = match unsigned_comp6 {
                Comp6Mode::StandardComp3 => (digits.get() / 2) + 1,
                Comp6Mode::UnsignedComp6 => digits.get().div_ceil(2),
            };
            let sign_rule = match (unsigned_comp6, sign) {
                (Comp6Mode::UnsignedComp6, _) => PackedSignRule::UnsignedComp6NoSignNibble,
                (Comp6Mode::StandardComp3, Signedness::Signed) => PackedSignRule::SignedStandard,
                (Comp6Mode::StandardComp3, Signedness::Unsigned) => {
                    PackedSignRule::UnsignedStandardF
                }
            };
            PackedByteLen::try_new(raw_bytes).ok().map(|byte_len| {
                (
                    FastDecimalStoreKind::PackedBcd {
                        byte_len,
                        digits: *digits,
                        sign_rule,
                    },
                    scale.get(),
                    digits.get(),
                )
            })
        }
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero: BlankZeroSpec::RetainZero,
        } if digits.get() <= 37 => {
            let kind = if *sign == NumericSignSpec::Unsigned
                && prog.formatting.internal_charset == HirInternalCharset::Ascii
            {
                FastDecimalStoreKind::UnsignedAsciiZoned {
                    byte_len: digits.get(),
                    digits: *digits,
                }
            } else {
                FastDecimalStoreKind::ZonedDisplay {
                    digits: *digits,
                    sign: *sign,
                    dialect: overpunch_dialect_for_formatting(prog.formatting),
                }
            };
            Some((kind, scale.get(), digits.get()))
        }
        _ => None,
    }
}

/// Counts decimal digits of `mag` (`>= 1` even when `mag == 0`).
///
/// # Arguments
///
/// * `mag` - Unsigned 128-bit magnitude.
const fn count_digits_u128(mut mag: u128) -> u8 {
    let mut d = 1_u8;
    while mag >= 10 {
        mag /= 10;
        d += 1;
    }
    d
}

/// Recursively classifies a division-free [`HirExpr`] into a [`FastDecimalExpr`].
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner resolving decimal literals.
#[must_use]
pub fn classify_fast_decimal_expr<'a>(
    expr: &'a HirExpr,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<FastDecimalExpr<'a>> {
    match expr {
        HirExpr::Place(pl) => {
            let (kind, scale, max_digits) = classify_fast_decimal_load(pl, prog)?;
            Some(FastDecimalExpr::Load {
                place: pl,
                kind,
                scale,
                max_digits,
            })
        }
        HirExpr::Const { value, .. } => match value {
            HirConstValue::Figurative(HirFigurative::Zero) => Some(FastDecimalExpr::Const {
                mantissa: 0,
                scale: 0,
                max_digits: 1,
            }),
            HirConstValue::Decimal { text, scale, sign } => {
                let raw_txt = interner.resolve_original(*text).unwrap_or("").trim();
                let is_neg = *sign == HirDecimalSign::Negative || raw_txt.starts_with('-');
                let mag: u128 = raw_txt.trim_start_matches(['+', '-']).parse().ok()?;
                if is_neg && mag == 0 {
                    return None;
                }
                let signed = i128::try_from(mag).ok()?;
                let max_digits = count_digits_u128(mag);
                let mantissa = if is_neg { -signed } else { signed };
                Some(FastDecimalExpr::Const {
                    mantissa,
                    scale: scale.get(),
                    max_digits,
                })
            }
            _ => None,
        },
        HirExpr::Neg(inner) => {
            let sub = classify_fast_decimal_expr(inner, prog, interner)?;
            let (scale, max_digits) = sub.scale_and_digits();
            Some(FastDecimalExpr::Neg {
                inner: Box::new(sub),
                scale,
                max_digits,
            })
        }
        HirExpr::Binary { op, lhs, rhs, .. } => match op {
            HirBinOp::Add | HirBinOp::Sub => {
                let l = classify_fast_decimal_expr(lhs, prog, interner)?;
                let r = classify_fast_decimal_expr(rhs, prog, interner)?;
                let align =
                    ScaleAlignPlan::try_align(l.scale_and_digits(), r.scale_and_digits(), 1)?;
                let kind = match op {
                    HirBinOp::Add => AddSubKind::Add,
                    _ => AddSubKind::Sub,
                };
                Some(FastDecimalExpr::AddSub {
                    kind,
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                    align,
                })
            }
            HirBinOp::Mul => {
                let l = classify_fast_decimal_expr(lhs, prog, interner)?;
                let r = classify_fast_decimal_expr(rhs, prog, interner)?;
                let (ls, ld) = l.scale_and_digits();
                let (rs, rd) = r.scale_and_digits();
                let scale = ls.saturating_add(rs);
                let max_digits = ld.saturating_add(rd);
                if !(-75..=75).contains(&scale) || max_digits > 75 {
                    return None;
                }
                Some(FastDecimalExpr::Mul {
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                    scale,
                    max_digits,
                })
            }
            _ => None,
        },
        HirExpr::M12Call(call) if call.refmod.is_none() => {
            classify_fast_decimal_mod_rem(call, prog, interner)
        }
        _ => None,
    }
}

/// Classifies an unscaled `FUNCTION MOD` or `FUNCTION REM` call inside [`classify_fast_decimal_expr`].
///
/// # Arguments
///
/// * `call` - Candidate [`HirM12FunctionCall`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
fn classify_fast_decimal_mod_rem<'a>(
    call: &'a HirM12FunctionCall,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<FastDecimalExpr<'a>> {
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
    let dividend = classify_fast_decimal_expr(lhs, prog, interner)?;
    let divisor = classify_fast_decimal_expr(rhs, prog, interner)?;
    let (ls, ld) = dividend.scale_and_digits();
    let (rs, rd) = divisor.scale_and_digits();
    if ls != 0 || rs != 0 || ld > 18 || rd > 18 {
        return None;
    }
    Some(FastDecimalExpr::IntModRem {
        semantics,
        dividend: Box::new(dividend),
        divisor: Box::new(divisor),
        max_digits: rd,
    })
}

/// Classifies a single-target `AssignArith` (or `Move`) into an inline [`FastDecimalArithPlan`].
///
/// # Arguments
///
/// * `dst_place` - Destination [`HirPlace`].
/// * `rounding` - Target [`HirRounding`] mode.
/// * `expr` - Source or right-hand [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
#[must_use]
pub fn try_classify_fast_decimal_arith<'a>(
    dst_place: &'a HirPlace,
    rounding: HirRounding,
    expr: &'a HirExpr,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<FastDecimalArithPlan<'a>> {
    let (dst_kind, dst_scale, dst_digits) = classify_fast_decimal_store(dst_place, prog)?;
    let dst_cap_digits = match dst_kind {
        FastDecimalStoreKind::BinaryNative {
            byte_width: 8,
            sign: Signedness::Unsigned,
            ..
        } => 20,
        FastDecimalStoreKind::BinaryNative { byte_width: 8, .. } => 19,
        _ => dst_digits,
    };

    if let HirExpr::Binary {
        op: HirBinOp::Div,
        lhs,
        rhs,
        ..
    } = expr
    {
        let dividend = classify_fast_decimal_expr(lhs, prog, interner)?;
        let divisor = classify_fast_decimal_expr(rhs, prog, interner)?;
        let (ls, ld) = dividend.scale_and_digits();
        let (rs, rd) = divisor.scale_and_digits();
        let shift_i32 = i32::from(dst_scale) - i32::from(ls) + i32::from(rs);
        if !(-74..=74).contains(&shift_i32) {
            return None;
        }
        let scale_shift = i16::try_from(shift_i32).unwrap_or(0);
        let (num_d, den_d) = if scale_shift >= 0 {
            let up = u8::try_from(scale_shift).unwrap_or(0);
            (ld.saturating_add(up), rd)
        } else {
            let down = u8::try_from(-scale_shift).unwrap_or(0);
            (ld, rd.saturating_add(down))
        };
        let req_digits = num_d.max(den_d).max(dst_cap_digits);
        let eval_width = FastNumericWidth::from_max_digits(req_digits)?;
        return Some(FastDecimalArithPlan {
            dst_place,
            dst_kind,
            dst_scale,
            rounding,
            zero_sign_policy: ZonedZeroSignPolicy::MovePositiveZero,
            rhs: FastDecimalRhs::TopDiv {
                dividend,
                divisor,
                scale_shift,
                eval_width,
            },
        });
    }

    let fast_expr = classify_fast_decimal_expr(expr, prog, interner)?;
    let (es, ed) = fast_expr.scale_and_digits();
    let diff = i32::from(dst_scale) - i32::from(es);
    if !(-74..=74).contains(&diff) {
        return None;
    }
    let scaled_d = if diff >= 0 {
        let up = u8::try_from(diff).unwrap_or(0);
        ed.saturating_add(up)
    } else {
        let drop = u8::try_from(-diff).unwrap_or(0);
        ed.max(drop)
    };
    let req_digits = scaled_d.max(dst_cap_digits);
    let eval_width = FastNumericWidth::from_max_digits(req_digits)?;
    Some(FastDecimalArithPlan {
        dst_place,
        dst_kind,
        dst_scale,
        rounding,
        zero_sign_policy: ZonedZeroSignPolicy::MovePositiveZero,
        rhs: FastDecimalRhs::Expr {
            expr: fast_expr,
            eval_width,
        },
    })
}

/// Returns `true` if `(lhs, rhs)` hits `DecimalEvalStack`'s `GnuCOBOL` raw-byte `UnsignedZoned` `< '0'` comparison rule.
///
/// # Arguments
///
/// * `lhs` - Left classified expression.
/// * `rhs` - Right classified expression.
/// * `prog` - Enclosing [`HirProgram`].
fn is_gnu_raw_zoned_zero_or_pair_cmp(
    lhs: &FastDecimalExpr<'_>,
    rhs: &FastDecimalExpr<'_>,
    prog: &HirProgram,
) -> bool {
    if prog.formatting.display_style == coblang_hir::HirDisplayStyle::IsoPicWidth {
        return false;
    }
    let is_zoned0 = |e: &FastDecimalExpr<'_>| {
        matches!(
            e,
            FastDecimalExpr::Load {
                kind: FastDecimalLoadKind::UnsignedAsciiZoned { .. },
                scale: 0,
                ..
            }
        )
    };
    let is_zero_const = |e: &FastDecimalExpr<'_>| {
        matches!(
            e,
            FastDecimalExpr::Const {
                mantissa: 0,
                scale: 0,
                ..
            }
        )
    };
    (is_zoned0(lhs) && is_zero_const(rhs)) || (is_zero_const(lhs) && is_zoned0(rhs))
}

/// Classifies a numeric relational comparison `lhs <op> rhs` into an inline [`FastDecimalCmpPlan`].
///
/// # Arguments
///
/// * `lhs` - Left [`HirExpr`].
/// * `rhs` - Right [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
#[must_use]
pub fn try_classify_fast_decimal_cmp<'a>(
    lhs: &'a HirExpr,
    rhs: &'a HirExpr,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<FastDecimalCmpPlan<'a>> {
    let fl = classify_fast_decimal_expr(lhs, prog, interner)?;
    let fr = classify_fast_decimal_expr(rhs, prog, interner)?;
    if is_gnu_raw_zoned_zero_or_pair_cmp(&fl, &fr, prog) {
        return None;
    }
    let align = ScaleAlignPlan::try_align(fl.scale_and_digits(), fr.scale_and_digits(), 0)?;
    let eval_width =
        FastNumericWidth::from_max_digits(align.max_digits).unwrap_or(FastNumericWidth::Bits256);
    Some(FastDecimalCmpPlan {
        lhs: fl,
        rhs: fr,
        align,
        eval_width,
    })
}

/// Emits an unsigned [`Uint256`] constant at `width` (`i64`, `i128`, or `i256`).
///
/// # Arguments
///
/// * `u` - Unsigned 256-bit value.
/// * `width` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_uint256_const<'ctx, 'b, 'e: 'b>(
    u: Uint256,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let limbs = u.limbs();
    let target_ty: Type<'ctx> = IntegerType::new(raw, width.bit_width()).into();
    let l0_i64 = i64::from_ne_bytes(limbs.first().copied().unwrap_or(0).to_ne_bytes());
    let num_limbs: usize = match width {
        FastNumericWidth::Bits64 => return emit_i64(l0_i64, block, prog_ctx, state, loc),
        FastNumericWidth::Bits128 => 2,
        FastNumericWidth::Bits256 => 4,
    };
    let c0 = emit_i64(l0_i64, block, prog_ctx, state, loc);
    let mut acc = append_val(
        block,
        arith::extui(c0, target_ty, loc),
        prog_ctx.fallback_val,
    );
    for (idx, &limb) in limbs.iter().enumerate().take(num_limbs).skip(1) {
        if limb != 0 {
            let li = i64::from_ne_bytes(limb.to_ne_bytes());
            let ci = emit_i64(li, block, prog_ctx, state, loc);
            let ext = append_val(
                block,
                arith::extui(ci, target_ty, loc),
                prog_ctx.fallback_val,
            );
            let sh_amt_64 = emit_i64(
                i64::try_from(idx * 64).unwrap_or(64),
                block,
                prog_ctx,
                state,
                loc,
            );
            let sh_amt = append_val(
                block,
                arith::extui(sh_amt_64, target_ty, loc),
                prog_ctx.fallback_val,
            );
            let shifted = append_val(block, arith::shli(ext, sh_amt, loc), prog_ctx.fallback_val);
            acc = append_val(block, arith::ori(acc, shifted, loc), prog_ctx.fallback_val);
        }
    }
    acc
}

/// Emits `10^exp` as an SSA constant at `width`.
///
/// # Arguments
///
/// * `exp` - Power-of-10 exponent (`0..=75`).
/// * `width` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_pow10_const<'ctx, 'b, 'e: 'b>(
    exp: u8,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let p = Uint256::pow10(exp).unwrap_or(Uint256::ONE);
    emit_uint256_const(p, width, block, prog_ctx, state, loc)
}

/// Sign-extends or truncates `val` from `src_width` to `dst_width`.
///
/// # Arguments
///
/// * `val` - Signed SSA integer at `src_width`.
/// * `src_width` - Current width.
/// * `dst_width` - Target width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn coerce_signed_width<'ctx, 'b, 'e: 'b>(
    val: Value<'ctx, 'b>,
    src_width: FastNumericWidth,
    dst_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    match src_width.bit_width().cmp(&dst_width.bit_width()) {
        core::cmp::Ordering::Equal => val,
        core::cmp::Ordering::Less => {
            let dst_ty: Type<'ctx> =
                IntegerType::new(state.ctx.raw(), dst_width.bit_width()).into();
            append_val(block, arith::extsi(val, dst_ty, loc), prog_ctx.fallback_val)
        }
        core::cmp::Ordering::Greater => {
            let dst_ty: Type<'ctx> =
                IntegerType::new(state.ctx.raw(), dst_width.bit_width()).into();
            append_val(
                block,
                arith::trunci(val, dst_ty, loc),
                prog_ctx.fallback_val,
            )
        }
    }
}

/// Controls whether the high nibble of the leading packed BCD byte is masked off (even digit count) or decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeadNibbleMode {
    /// Decode both the high `(b >> 4) * 10` and low `(b & 0x0F)` nibbles.
    KeepBothNibbles,
    /// Mask off the unused leading pad nibble and keep only `(b & 0x0F)`.
    MaskHighNibble,
}

/// Applies trailing BCD sign-nibble negation (`0x0B` or `0x0D`) to unpacked magnitude `mag`.
///
/// # Arguments
///
/// * `last_b` - Least-significant packed byte holding the sign nibble in `last_b & 0x0F`.
/// * `mag` - Unpacked unsigned decimal magnitude at `out_w`.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_apply_packed_sign_nibble<'ctx, 'b, 'e: 'b>(
    last_b: Value<'ctx, 'b>,
    mag: Value<'ctx, 'b>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let c15_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
        prog_ctx.fallback_val,
    );
    let sign_nib = append_val(
        block,
        arith::andi(last_b, c15_i8, loc),
        prog_ctx.fallback_val,
    );
    let neg_std_nib = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0D).into(), loc),
        prog_ctx.fallback_val,
    );
    let neg_alt_nib = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0B).into(), loc),
        prog_ctx.fallback_val,
    );
    let is_d = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, sign_nib, neg_std_nib, loc),
        prog_ctx.fallback_val,
    );
    let is_b = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, sign_nib, neg_alt_nib, loc),
        prog_ctx.fallback_val,
    );
    let is_neg = append_val(block, arith::ori(is_d, is_b, loc), prog_ctx.fallback_val);
    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let sign_mask = append_val(
        block,
        arith::extsi(is_neg, out_ty, loc),
        prog_ctx.fallback_val,
    );
    let xored = append_val(
        block,
        arith::xori(mag, sign_mask, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::subi(xored, sign_mask, loc),
        prog_ctx.fallback_val,
    )
}

/// Reduces big-endian decimal limbs `(value, digit_span)` in `O(log2 D)` parallel pairwise rounds
/// so LLVM's SLP vectorizer lowers wide `COMP-3` and `ZonedDecimal` unpacks into SIMD multiply-add trees.
///
/// # Arguments
///
/// * `limbs` - Non-empty most-significant-first `(limb_val, decimal_digits)` slice.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_decimal_radix_tree_reduce<'ctx, 'b, 'e: 'b>(
    mut limbs: Vec<(Value<'ctx, 'b>, u8)>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    while limbs.len() > 1 {
        let mut next_round = Vec::with_capacity(limbs.len().div_ceil(2));
        let (pairs, rem) = limbs.as_chunks::<2>();
        for &[(hi_v, hi_d), (lo_v, lo_d)] in pairs {
            let scale_f = emit_pow10_const(lo_d, out_w, block, prog_ctx, state, loc);
            let scaled = append_val(
                block,
                arith::muli(hi_v, scale_f, loc),
                prog_ctx.fallback_val,
            );
            let merged = append_val(block, arith::addi(scaled, lo_v, loc), prog_ctx.fallback_val);
            next_round.push((merged, hi_d.saturating_add(lo_d)));
        }
        next_round.extend_from_slice(rem);
        limbs = next_round;
    }
    limbs.first().map_or(prog_ctx.fallback_val, |&(val, _)| val)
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

/// Unpacks an unsigned `COMP-6` (no trailing sign nibble) byte array into an integer at `out_w`.
///
/// # Arguments
///
/// * `spec` - Source pointer and BCD byte/digit layout.
/// * `out_w` - Target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_comp6_unsigned<'ctx, 'b, 'e: 'b>(
    spec: &PackedBcdUnpackSpec<'ctx, 'b>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let n_bytes = usize::from(spec.byte_len.get());
    let d_cnt = spec.digits.get();
    let first_mode = if (d_cnt & 1) == 1 {
        LeadNibbleMode::MaskHighNibble
    } else {
        LeadNibbleMode::KeepBothNibbles
    };
    let mut limbs = Vec::with_capacity(n_bytes);
    let first_p = emit_load_and_decode_bcd_pair(
        &BcdPairLoadSpec {
            ptr: spec.ptr,
            idx: 0,
            mode: first_mode,
            out_w,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    limbs.push((first_p, if (d_cnt & 1) == 1 { 1 } else { 2 }));
    for idx in 1..n_bytes {
        let p = emit_load_and_decode_bcd_pair(
            &BcdPairLoadSpec {
                ptr: spec.ptr,
                idx,
                mode: LeadNibbleMode::KeepBothNibbles,
                out_w,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((p, 2));
    }
    emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc)
}

/// Loads byte `spec.idx` from `spec.ptr` and decodes its BCD digit nibble pair into `spec.out_w`.
///
/// # Arguments
///
/// * `spec` - Base pointer, byte offset, nibble mode, and target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_and_decode_bcd_pair<'ctx, 'b, 'e: 'b>(
    spec: &BcdPairLoadSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let out_ty: Type<'ctx> = IntegerType::new(raw, spec.out_w.bit_width()).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let b_ptr = if spec.idx == 0 {
        spec.ptr
    } else {
        let off = emit_i64(
            i64::try_from(spec.idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, spec.ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let b = append_val(
        block,
        llvm::load(raw, b_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let c15_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
        prog_ctx.fallback_val,
    );
    match spec.mode {
        LeadNibbleMode::MaskHighNibble => {
            let lo = append_val(block, arith::andi(b, c15_i8, loc), prog_ctx.fallback_val);
            append_val(block, arith::extui(lo, out_ty, loc), prog_ctx.fallback_val)
        }
        LeadNibbleMode::KeepBothNibbles => {
            let c4_i8 = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 4).into(), loc),
                prog_ctx.fallback_val,
            );
            let c10_i8 = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 10).into(), loc),
                prog_ctx.fallback_val,
            );
            let hi = append_val(block, arith::shrui(b, c4_i8, loc), prog_ctx.fallback_val);
            let lo = append_val(block, arith::andi(b, c15_i8, loc), prog_ctx.fallback_val);
            let hi10 = append_val(block, arith::muli(hi, c10_i8, loc), prog_ctx.fallback_val);
            let pair8 = append_val(block, arith::addi(hi10, lo, loc), prog_ctx.fallback_val);
            append_val(
                block,
                arith::extui(pair8, out_ty, loc),
                prog_ctx.fallback_val,
            )
        }
    }
}

/// Loads byte `idx` from `ptr` as an `i8` SSA value.
///
/// # Arguments
///
/// * `ptr` - Base pointer (`!llvm.ptr`).
/// * `idx` - Zero-based byte offset.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_packed_byte<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    idx: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let b_ptr = if idx == 0 {
        ptr
    } else {
        let off = emit_i64(i64::try_from(idx).unwrap_or(0), block, prog_ctx, state, loc);
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    append_val(
        block,
        llvm::load(raw, b_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    )
}

/// Emits BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`) unpacking into a signed `i64` or `i128` SSA integer,
/// outlining `19..=37`-digit unpacks into a deduplicated module-private helper under `FastDecimalLoweringPolicy`.
///
/// # Arguments
///
/// * `spec` - Source pointer and BCD layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_comp3_to_int<'ctx, 'b, 'e: 'b>(
    spec: &PackedBcdUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let d_cnt = spec.digits.get();
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state.decimal_policy.should_outline_codec_digits(d_cnt) {
        let key = OutlinedDecimalHelperKey::UnpackPackedBcd {
            byte_len: spec.byte_len,
            digits: spec.digits,
            sign_rule: spec.sign_rule,
        };
        let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), out_w.bit_width()).into();
        let res = emit_call_outlined_decimal_helper(
            key,
            &[spec.ptr],
            &[out_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        return (val, out_w);
    }
    emit_unpack_comp3_to_int_inline(spec, block, prog_ctx, state, loc)
}

/// Emits unrolled inline BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`) unpacking into a signed `i64` or `i128` SSA integer.
///
/// # Arguments
///
/// * `spec` - Source pointer and BCD layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_comp3_to_int_inline<'ctx, 'b, 'e: 'b>(
    spec: &PackedBcdUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let raw = state.ctx.raw();
    let n_bytes = usize::from(spec.byte_len.get());
    let d_cnt = spec.digits.get();
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if spec.sign_rule == PackedSignRule::UnsignedComp6NoSignNibble {
        let acc = emit_unpack_comp6_unsigned(spec, out_w, block, prog_ctx, state, loc);
        return (acc, out_w);
    }

    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let mut limbs = Vec::with_capacity(n_bytes);
    for idx in 0..n_bytes.saturating_sub(1) {
        let mode = if idx == 0 && (d_cnt & 1) == 0 {
            LeadNibbleMode::MaskHighNibble
        } else {
            LeadNibbleMode::KeepBothNibbles
        };
        let p = emit_load_and_decode_bcd_pair(
            &BcdPairLoadSpec {
                ptr: spec.ptr,
                idx,
                mode,
                out_w,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((p, 2));
    }
    let last_b = emit_load_packed_byte(
        spec.ptr,
        n_bytes.saturating_sub(1),
        block,
        prog_ctx,
        state,
        loc,
    );
    let c4_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 4).into(), loc),
        prog_ctx.fallback_val,
    );
    let last_hi8 = append_val(
        block,
        arith::shrui(last_b, c4_i8, loc),
        prog_ctx.fallback_val,
    );
    let last_d = append_val(
        block,
        arith::extui(last_hi8, out_ty, loc),
        prog_ctx.fallback_val,
    );
    limbs.push((last_d, 1));
    let mag = emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc);
    if !spec.sign_rule.is_signed() {
        return (mag, out_w);
    }
    let signed_res = emit_apply_packed_sign_nibble(last_b, mag, out_w, block, prog_ctx, state, loc);
    (signed_res, out_w)
}

/// Emits a 1D integer vector splat `arith.constant dense<val> : vector<lanes x i{bits}>`.
///
/// # Arguments
///
/// * `val` - Signed integer splat value.
/// * `geom` - `(lanes, bits)` SIMD lane count (`2`, `4`, `8`, or `16`) and scalar lane bit width (`8`, `16`, `32`, or `64`).
/// * `vec_ty` - Parsed MLIR vector `Type`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_vec_splat_const<'ctx, 'b, 'e: 'b>(
    val: i64,
    geom: (u8, u8),
    vec_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (lanes, bits) = geom;
    let raw = state.ctx.raw();
    let spec = format!("dense<{val}> : vector<{lanes}xi{bits}>");
    let fallback_attr: Attribute<'ctx> =
        IntegerAttribute::new(IntegerType::new(raw, 64).into(), 0).into();
    let attr = Attribute::parse(raw, &spec).unwrap_or(fallback_attr);
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("arith.constant", loc)
            .add_attributes(&[(Identifier::new(raw, "value"), attr)])
            .add_results(&[vec_ty])
            .build(),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Emits `llvm.shufflevector %vec, %vec [mask]` producing `out_vec_ty`.
///
/// # Arguments
///
/// * `vec` - Source 1D SIMD vector SSA value.
/// * `mask` - Lane selection indices.
/// * `out_vec_ty` - Resulting 1D SIMD vector [`Type`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_vec_self_shuffle<'ctx, 'b, 'e: 'b>(
    vec: Value<'ctx, 'b>,
    mask: &[i32],
    out_vec_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let mask_attr: Attribute<'ctx> = DenseI32ArrayAttribute::new(raw, mask).into();
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.shufflevector", loc)
            .add_operands(&[vec, vec])
            .add_attributes(&[(Identifier::new(raw, "mask"), mask_attr)])
            .add_results(&[out_vec_ty])
            .build(),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Emits `llvm.extractelement %vec[%lane_idx : i32] -> elem_ty`.
///
/// # Arguments
///
/// * `vec` - Source 1D SIMD vector SSA value.
/// * `lane_idx` - Zero-based lane ordinal.
/// * `elem_ty` - Extracted scalar element [`Type`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_vec_extract_lane<'ctx, 'b, 'e: 'b>(
    vec: Value<'ctx, 'b>,
    lane_idx: i32,
    elem_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let idx_v = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i32_ty, i64::from(lane_idx)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let op = crate::ops::unwrap_built_op(
        OperationBuilder::new("llvm.extractelement", loc)
            .add_operands(&[vec, idx_v])
            .add_results(&[elem_ty])
            .build(),
        loc,
    );
    append_val(block, op, prog_ctx.fallback_val)
}

/// Loads `8` plain zoned digit bytes (`ptr + byte_off`) as `vector<8xi8>` and reduces them via
/// SIMD pairwise `10*hi+lo` -> `100*hi+lo` -> `10000*hi+lo` dot-products into `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_off` - Zero-based starting byte offset.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_zoned_8_simd<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_off: usize,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let v8i8 = Type::parse(raw, "vector<8xi8>").unwrap_or(i64_ty);

    let load_ptr = if byte_off == 0 {
        ptr
    } else {
        let off = emit_i64(
            i64::try_from(byte_off).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let raw_vec = append_val(
        block,
        llvm::load(raw, load_ptr, v8i8, loc, opts),
        prog_ctx.fallback_val,
    );
    let mask_0f = emit_vec_splat_const(0x0F, (8, 8), v8i8, block, prog_ctx, state, loc);
    let splat_10 = emit_vec_splat_const(10, (8, 8), v8i8, block, prog_ctx, state, loc);
    let nib_vec = append_val(
        block,
        arith::andi(raw_vec, mask_0f, loc),
        prog_ctx.fallback_val,
    );
    let ge10 = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    let sub10 = append_val(
        block,
        arith::subi(nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    let dig8 = append_val(
        block,
        arith::select(ge10, sub10, nib_vec, loc),
        prog_ctx.fallback_val,
    );
    let total_32 = reduce_digit_vec8_to_u32(dig8, block, prog_ctx, state, loc);
    append_val(
        block,
        arith::extui(total_32, out_ty, loc),
        prog_ctx.fallback_val,
    )
}

/// Reduces an 8-lane decimal digit `vector<8xi8>` (`0..=9` per lane) into a big-endian `i32` (`0..=99_999_999`).
///
/// # Arguments
///
/// * `dig8` - `vector<8xi8>` digit vector (`d0..d7`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn reduce_digit_vec8_to_u32<'ctx, 'b, 'e: 'b>(
    dig8: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let v8i16 = Type::parse(raw, "vector<8xi16>").unwrap_or(i64_ty);
    let v4i16 = Type::parse(raw, "vector<4xi16>").unwrap_or(i64_ty);
    let v4i32 = Type::parse(raw, "vector<4xi32>").unwrap_or(i64_ty);
    let v2i32 = Type::parse(raw, "vector<2xi32>").unwrap_or(i64_ty);

    let w16 = append_val(block, arith::extui(dig8, v8i16, loc), prog_ctx.fallback_val);
    let ev16 = emit_vec_self_shuffle(w16, &[0, 2, 4, 6], v4i16, block, prog_ctx, state, loc);
    let od16 = emit_vec_self_shuffle(w16, &[1, 3, 5, 7], v4i16, block, prog_ctx, state, loc);
    let c10_16 = emit_vec_splat_const(10, (4, 16), v4i16, block, prog_ctx, state, loc);
    let ev16_mul = append_val(block, arith::muli(ev16, c10_16, loc), prog_ctx.fallback_val);
    let p4 = append_val(
        block,
        arith::addi(ev16_mul, od16, loc),
        prog_ctx.fallback_val,
    );

    let w32 = append_val(block, arith::extui(p4, v4i32, loc), prog_ctx.fallback_val);
    let ev32 = emit_vec_self_shuffle(w32, &[0, 2], v2i32, block, prog_ctx, state, loc);
    let od32 = emit_vec_self_shuffle(w32, &[1, 3], v2i32, block, prog_ctx, state, loc);
    let c100_32 = emit_vec_splat_const(100, (2, 32), v2i32, block, prog_ctx, state, loc);
    let ev32_mul = append_val(
        block,
        arith::muli(ev32, c100_32, loc),
        prog_ctx.fallback_val,
    );
    let p2 = append_val(
        block,
        arith::addi(ev32_mul, od32, loc),
        prog_ctx.fallback_val,
    );

    let hi32 = emit_vec_extract_lane(p2, 0, i32_ty, block, prog_ctx, state, loc);
    let lo32 = emit_vec_extract_lane(p2, 1, i32_ty, block, prog_ctx, state, loc);
    let c10000_32 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i32_ty, 10_000).into(), loc),
        prog_ctx.fallback_val,
    );
    let hi_scaled = append_val(
        block,
        arith::muli(hi32, c10000_32, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::addi(hi_scaled, lo32, loc),
        prog_ctx.fallback_val,
    )
}

/// Loads `16` zoned bytes from `ptr + byte_off` as `vector<16xi8>` and clamps each lane to `0..=9`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_off` - Zero-based starting byte offset.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_clamped_zoned_16_vec<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_off: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let v16i8 = Type::parse(raw, "vector<16xi8>").unwrap_or(i64_ty);
    let load_ptr = if byte_off == 0 {
        ptr
    } else {
        let off = emit_i64(
            i64::try_from(byte_off).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
    let raw_vec = append_val(
        block,
        llvm::load(raw, load_ptr, v16i8, loc, opts),
        prog_ctx.fallback_val,
    );
    let mask_0f = emit_vec_splat_const(0x0F, (16, 8), v16i8, block, prog_ctx, state, loc);
    let splat_10 = emit_vec_splat_const(10, (16, 8), v16i8, block, prog_ctx, state, loc);
    let nib_vec = append_val(
        block,
        arith::andi(raw_vec, mask_0f, loc),
        prog_ctx.fallback_val,
    );
    let ge10 = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    let sub10 = append_val(
        block,
        arith::subi(nib_vec, splat_10, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::select(ge10, sub10, nib_vec, loc),
        prog_ctx.fallback_val,
    )
}

/// Loads `16` plain zoned digit bytes (`ptr + byte_off`) as `vector<16xi8>` (`v128.load` on WASM `simd128`)
/// and reduces all 16 digits in parallel SIMD lanes into `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_off` - Zero-based starting byte offset.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_zoned_16_simd<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_off: usize,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let v16i16 = Type::parse(raw, "vector<16xi16>").unwrap_or(i64_ty);
    let v8i16 = Type::parse(raw, "vector<8xi16>").unwrap_or(i64_ty);
    let v8i32 = Type::parse(raw, "vector<8xi32>").unwrap_or(i64_ty);
    let v4i32 = Type::parse(raw, "vector<4xi32>").unwrap_or(i64_ty);
    let v4i64 = Type::parse(raw, "vector<4xi64>").unwrap_or(i64_ty);
    let v2i64 = Type::parse(raw, "vector<2xi64>").unwrap_or(i64_ty);

    let dig16 = emit_load_clamped_zoned_16_vec(ptr, byte_off, block, prog_ctx, state, loc);

    let w16 = append_val(
        block,
        arith::extui(dig16, v16i16, loc),
        prog_ctx.fallback_val,
    );
    let ev16 = emit_vec_self_shuffle(
        w16,
        &[0, 2, 4, 6, 8, 10, 12, 14],
        v8i16,
        block,
        prog_ctx,
        state,
        loc,
    );
    let od16 = emit_vec_self_shuffle(
        w16,
        &[1, 3, 5, 7, 9, 11, 13, 15],
        v8i16,
        block,
        prog_ctx,
        state,
        loc,
    );
    let c10_16 = emit_vec_splat_const(10, (8, 16), v8i16, block, prog_ctx, state, loc);
    let p8 = append_val(
        block,
        arith::addi(
            append_val(block, arith::muli(ev16, c10_16, loc), prog_ctx.fallback_val),
            od16,
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let w32 = append_val(block, arith::extui(p8, v8i32, loc), prog_ctx.fallback_val);
    let ev32 = emit_vec_self_shuffle(w32, &[0, 2, 4, 6], v4i32, block, prog_ctx, state, loc);
    let od32 = emit_vec_self_shuffle(w32, &[1, 3, 5, 7], v4i32, block, prog_ctx, state, loc);
    let c100_32 = emit_vec_splat_const(100, (4, 32), v4i32, block, prog_ctx, state, loc);
    let p4 = append_val(
        block,
        arith::addi(
            append_val(
                block,
                arith::muli(ev32, c100_32, loc),
                prog_ctx.fallback_val,
            ),
            od32,
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let w64 = append_val(block, arith::extui(p4, v4i64, loc), prog_ctx.fallback_val);
    let ev64 = emit_vec_self_shuffle(w64, &[0, 2], v2i64, block, prog_ctx, state, loc);
    let od64 = emit_vec_self_shuffle(w64, &[1, 3], v2i64, block, prog_ctx, state, loc);
    let c10000_64 = emit_vec_splat_const(10_000, (2, 64), v2i64, block, prog_ctx, state, loc);
    let p2 = append_val(
        block,
        arith::addi(
            append_val(
                block,
                arith::muli(ev64, c10000_64, loc),
                prog_ctx.fallback_val,
            ),
            od64,
            loc,
        ),
        prog_ctx.fallback_val,
    );

    let hi64 = emit_vec_extract_lane(p2, 0, i64_ty, block, prog_ctx, state, loc);
    let lo64 = emit_vec_extract_lane(p2, 1, i64_ty, block, prog_ctx, state, loc);
    let c1e8 = emit_i64(100_000_000, block, prog_ctx, state, loc);
    let hi_scaled = append_val(block, arith::muli(hi64, c1e8, loc), prog_ctx.fallback_val);
    let total_64 = append_val(
        block,
        arith::addi(hi_scaled, lo64, loc),
        prog_ctx.fallback_val,
    );
    coerce_signed_width(
        total_64,
        FastNumericWidth::Bits64,
        out_w,
        block,
        prog_ctx,
        state,
        loc,
    )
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

/// Appends plain zoned digit limbs from `window.ptr[window.start_off .. window.start_off + window.count]` into `limbs`.
///
/// Uses 16-byte (`vector<16xi8>`) and 8-byte (`vector<8xi8>`) SIMD blocks whenever `window.count >= 8`.
///
/// # Arguments
///
/// * `window` - Base pointer, contiguous plain-digit byte window, and target `FastNumericWidth`.
/// * `limbs` - Mutable `(limb_val, digit_span)` accumulator list.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn append_plain_zoned_limbs_simd<'ctx, 'b, 'e: 'b>(
    window: &PlainZonedWindowSpec<'ctx, 'b>,
    limbs: &mut Vec<(Value<'ctx, 'b>, u8)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let mut cur_off = window.start_off;
    let mut rem = window.count;
    while rem >= 16 {
        let v16 = emit_unpack_zoned_16_simd(
            window.ptr,
            cur_off,
            window.out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((v16, 16));
        cur_off += 16;
        rem -= 16;
    }
    if rem >= 8 {
        let v8 = emit_unpack_zoned_8_simd(
            window.ptr,
            cur_off,
            window.out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((v8, 8));
        cur_off += 8;
        rem -= 8;
    }
    for idx in 0..rem {
        let limb = emit_load_plain_zoned_limb(
            window.ptr,
            cur_off + idx,
            window.out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((limb, 1));
    }
}

/// Emits unrolled / `simd128`-vectorized inline unsigned ASCII `ZonedDecimal` (`PIC 9(1..37)`) unpacking (`(b & 0x0F) % 10`).
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `byte_len` - Number of ASCII digit bytes (`1..=37`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_unpack_unsigned_zoned_ascii<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_len: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if byte_len <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state.decimal_policy.should_outline_codec_digits(byte_len) {
        let key = OutlinedDecimalHelperKey::UnpackUnsignedAsciiZoned { byte_len };
        let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), out_w.bit_width()).into();
        let res =
            emit_call_outlined_decimal_helper(key, &[ptr], &[out_ty], block, prog_ctx, state, loc);
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        return (val, out_w);
    }
    emit_unpack_unsigned_zoned_ascii_inline(ptr, byte_len, block, prog_ctx, state, loc)
}

/// Emits inline `simd128`-vectorized unsigned ASCII `ZonedDecimal` (`PIC 9(1..37)`) unpacking (`(b & 0x0F) % 10`).
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `byte_len` - Number of ASCII digit bytes (`1..=37`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_unsigned_zoned_ascii_inline<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_len: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if byte_len <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let mut limbs = Vec::with_capacity(usize::from(byte_len));
    append_plain_zoned_limbs_simd(
        &PlainZonedWindowSpec {
            ptr,
            start_off: 0,
            count: usize::from(byte_len),
            out_w,
        },
        &mut limbs,
        block,
        prog_ctx,
        state,
        loc,
    );
    let acc = emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc);
    (acc, out_w)
}

/// Divides unsigned 128-bit `num` by `10^exp` (`0 <= exp <= 38`) using chained base-`2^32`
///
/// 64-bit constant-divisor short-division stages (`<= 10^9`), returning `(quotient, remainder)`
/// with zero 128-bit software `__udivti3` / `__umodti3` helper calls.
///
/// # Arguments
///
/// * `num` - Unsigned 128-bit dividend (`0..=u128::MAX`).
/// * `exp` - Compile-time power-of-10 exponent (`0..=38`).
#[must_use]
pub const fn udiv_rem_u128_by_pow10_split64(num: u128, exp: u8) -> (u128, u128) {
    if exp == 0 {
        return (num, 0);
    }
    let mut hi = (num >> 64) as u64;
    let mut lo = (num & 0xFFFF_FFFF_FFFF_FFFF) as u64;
    let mut rem_exp = exp;
    while rem_exp > 0 {
        let step = if rem_exp > 9 { 9 } else { rem_exp };
        rem_exp -= step;
        let mut d = 1_u64;
        let mut k = 0_u8;
        while k < step {
            d *= 10;
            k += 1;
        }
        let q_hi = hi / d;
        let r_hi = hi % d;
        let mid = (r_hi << 32) | (lo >> 32);
        let q_mid = mid / d;
        let r_mid = mid % d;
        let bot = (r_mid << 32) | (lo & 0xFFFF_FFFF);
        let q_bot = bot / d;
        hi = q_hi;
        lo = (q_mid << 32) | q_bot;
    }
    let q = ((hi as u128) << 64) | (lo as u128);
    let mut p10 = 1_u128;
    let mut idx = 0_u8;
    while idx < exp {
        p10 = p10.wrapping_mul(10);
        idx += 1;
    }
    let r = num.wrapping_sub(q.wrapping_mul(p10));
    (q, r)
}

/// Performs one base-`2^32` 64-bit short-division stage dividing `(hi_64, lo_64)` by `10^step` (`1 <= step <= 9`).
///
/// # Arguments
///
/// * `limbs` - `(hi_64, lo_64)` unsigned 64-bit halves.
/// * `step` - Current decimal exponent step (`1..=9`).
/// * `consts` - `(c32_64, mask_lo32)` shift/mask constants.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_split64_div_pow10_step<'ctx, 'b, 'e: 'b>(
    limbs: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    step: u8,
    consts: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (hi_64, lo_64) = limbs;
    let (c32_64, mask_lo32) = consts;
    let pow_step = 10_u64.pow(u32::from(step));
    let divisor_val = emit_i64(
        i64::try_from(pow_step).unwrap_or(1),
        block,
        prog_ctx,
        state,
        loc,
    );
    let q_hi = append_val(
        block,
        arith::divui(hi_64, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_hi = append_val(
        block,
        arith::remui(hi_64, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_hi_sh = append_val(block, arith::shli(r_hi, c32_64, loc), prog_ctx.fallback_val);
    let lo_hi32 = append_val(
        block,
        arith::shrui(lo_64, c32_64, loc),
        prog_ctx.fallback_val,
    );
    let mid = append_val(
        block,
        arith::ori(r_hi_sh, lo_hi32, loc),
        prog_ctx.fallback_val,
    );
    let q_mid = append_val(
        block,
        arith::divui(mid, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_mid = append_val(
        block,
        arith::remui(mid, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let r_mid_sh = append_val(
        block,
        arith::shli(r_mid, c32_64, loc),
        prog_ctx.fallback_val,
    );
    let lo_lo32 = append_val(
        block,
        arith::andi(lo_64, mask_lo32, loc),
        prog_ctx.fallback_val,
    );
    let bot = append_val(
        block,
        arith::ori(r_mid_sh, lo_lo32, loc),
        prog_ctx.fallback_val,
    );
    let q_bot = append_val(
        block,
        arith::divui(bot, divisor_val, loc),
        prog_ctx.fallback_val,
    );
    let q_mid_sh = append_val(
        block,
        arith::shli(q_mid, c32_64, loc),
        prog_ctx.fallback_val,
    );
    let next_lo = append_val(
        block,
        arith::ori(q_mid_sh, q_bot, loc),
        prog_ctx.fallback_val,
    );
    (q_hi, next_lo)
}

/// Emits `(num_128 / 10^exp, num_128 % 10^exp)` for unsigned `i128` `num_128` (`1 <= exp <= 38`)
///
/// using chained 64-bit constant-divisor short-division stages so WebAssembly lowers every step
/// to native `i64` magic-multiply arithmetic with zero `__udivti3` / `__umodti3` libcalls.
///
/// # Arguments
///
/// * `num_128` - Unsigned `i128` dividend SSA value.
/// * `exp` - Compile-time power-of-10 exponent (`1..=38`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_udiv_rem_u128_by_pow10<'ctx, 'b, 'e: 'b>(
    num_128: Value<'ctx, 'b>,
    exp: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
    let c64_128 = emit_uint256_const(
        Uint256::from_u64(64),
        FastNumericWidth::Bits128,
        block,
        prog_ctx,
        state,
        loc,
    );
    let hi_shifted = append_val(
        block,
        arith::shrui(num_128, c64_128, loc),
        prog_ctx.fallback_val,
    );
    let mut hi_64 = append_val(
        block,
        arith::trunci(hi_shifted, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let mut lo_64 = append_val(
        block,
        arith::trunci(num_128, i64_ty, loc),
        prog_ctx.fallback_val,
    );
    let consts = (
        emit_i64(32, block, prog_ctx, state, loc),
        emit_i64(0xFFFF_FFFF, block, prog_ctx, state, loc),
    );

    let mut rem_exp = exp;
    while rem_exp > 0 {
        let step = rem_exp.min(9);
        rem_exp -= step;
        (hi_64, lo_64) =
            emit_split64_div_pow10_step((hi_64, lo_64), step, consts, block, prog_ctx, state, loc);
    }

    let hi_128 = append_val(
        block,
        arith::extui(hi_64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let lo_128 = append_val(
        block,
        arith::extui(lo_64, i128_ty, loc),
        prog_ctx.fallback_val,
    );
    let hi_pos = append_val(
        block,
        arith::shli(hi_128, c64_128, loc),
        prog_ctx.fallback_val,
    );
    let q_128 = append_val(
        block,
        arith::ori(hi_pos, lo_128, loc),
        prog_ctx.fallback_val,
    );
    let den_128 = emit_pow10_const(exp, FastNumericWidth::Bits128, block, prog_ctx, state, loc);
    let prod_128 = append_val(
        block,
        arith::muli(q_128, den_128, loc),
        prog_ctx.fallback_val,
    );
    let r_128 = append_val(
        block,
        arith::subi(num_128, prod_128, loc),
        prog_ctx.fallback_val,
    );
    (q_128, r_128)
}

/// Extracts `digits` (`1..=37`) decimal `i8` nibbles (`0..=9`, ordered most-significant to least-significant)
///
/// from unsigned `mag_val`, splitting into 18-digit `u64` chunks so LLVM lowers `/ 10` and `% 10` via 64-bit magic multiplies.
///
/// # Arguments
///
/// * `mag_val` - Unsigned magnitude (`0 <= mag_val < 10^digits`) at `mag_width` (`Bits64` or `Bits128`).
/// * `mag_width` - Width of `mag_val`.
/// * `digits` - Number of decimal digits to extract (`1..=37`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_extract_decimal_digits_i8<'ctx, 'b, 'e: 'b>(
    mag_val: Value<'ctx, 'b>,
    mag_width: FastNumericWidth,
    digits: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let c10_64 = emit_i64(10, block, prog_ctx, state, loc);
    let mut rev_digits = Vec::with_capacity(usize::from(digits));
    let mut cur = mag_val;
    let mut rem_count = digits;

    while rem_count > 0 {
        let chunk_len = rem_count.min(18);
        let mut chunk_64 = if rem_count <= 18 {
            rem_count = 0;
            if mag_width == FastNumericWidth::Bits64 {
                cur
            } else {
                append_val(
                    block,
                    arith::trunci(cur, i64_ty, loc),
                    prog_ctx.fallback_val,
                )
            }
        } else {
            rem_count -= 18;
            let (q_next, lo) = emit_udiv_rem_u128_by_pow10(cur, 18, block, prog_ctx, state, loc);
            cur = q_next;
            append_val(block, arith::trunci(lo, i64_ty, loc), prog_ctx.fallback_val)
        };
        for idx in 0..chunk_len {
            let d64 = append_val(
                block,
                arith::remui(chunk_64, c10_64, loc),
                prog_ctx.fallback_val,
            );
            if idx + 1 < chunk_len {
                chunk_64 = append_val(
                    block,
                    arith::divui(chunk_64, c10_64, loc),
                    prog_ctx.fallback_val,
                );
            }
            let d8 = append_val(block, arith::trunci(d64, i8_ty, loc), prog_ctx.fallback_val);
            rev_digits.push(d8);
        }
    }
    rev_digits.reverse();
    rev_digits
}

/// Stores a slice of `i8` SSA byte values to `dst_ptr`, coalescing `16`-byte (`vector<16xi8>`)
/// and `8`-byte (`vector<8xi8>`) runs into single unaligned SIMD stores (`v128.store` on WASM `simd128`).
///
/// # Arguments
///
/// * `bytes` - Ordered `i8` SSA byte values to write starting at `dst_ptr`.
/// * `dst_ptr` - Base destination pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_store_bytes_simd<'ctx, 'b, 'e: 'b>(
    bytes: &[Value<'ctx, 'b>],
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let mut cur_off = 0_usize;

    let store_vec_chunk = |chunk: &[Value<'ctx, 'b>], off_bytes: usize, vec_spec: &str| {
        let vec_ty = Type::parse(raw, vec_spec).unwrap_or(i64_ty);
        let undef_op = crate::ops::unwrap_built_op(
            OperationBuilder::new("llvm.mlir.undef", loc)
                .add_results(&[vec_ty])
                .build(),
            loc,
        );
        let mut acc_vec = append_val(block, undef_op, prog_ctx.fallback_val);
        for (lane, &b_val) in chunk.iter().enumerate() {
            let idx_v = append_val(
                block,
                arith::constant(
                    raw,
                    IntegerAttribute::new(i32_ty, i64::try_from(lane).unwrap_or(0)).into(),
                    loc,
                ),
                prog_ctx.fallback_val,
            );
            let ins_op = crate::ops::unwrap_built_op(
                OperationBuilder::new("llvm.insertelement", loc)
                    .add_operands(&[acc_vec, b_val, idx_v])
                    .add_results(&[vec_ty])
                    .build(),
                loc,
            );
            acc_vec = append_val(block, ins_op, prog_ctx.fallback_val);
        }
        let c_ptr = if off_bytes == 0 {
            dst_ptr
        } else {
            let off_v = emit_i64(
                i64::try_from(off_bytes).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, dst_ptr, &[off_v], i8_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            )
        };
        let opts = llvm::LoadStoreOptions::new().align(Some(IntegerAttribute::new(i64_ty, 1)));
        let _ignored = block.append_operation(llvm::store(raw, acc_vec, c_ptr, loc, opts));
    };

    while let Some(chunk16) = bytes.get(cur_off..cur_off + 16) {
        store_vec_chunk(chunk16, cur_off, "vector<16xi8>");
        cur_off += 16;
    }
    if let Some(chunk8) = bytes.get(cur_off..cur_off + 8) {
        store_vec_chunk(chunk8, cur_off, "vector<8xi8>");
        cur_off += 8;
    }
    for (rel_idx, &b_val) in bytes.get(cur_off..).unwrap_or(&[]).iter().enumerate() {
        let byte_idx = cur_off + rel_idx;
        let b_ptr = if byte_idx == 0 {
            dst_ptr
        } else {
            let off = emit_i64(
                i64::try_from(byte_idx).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, dst_ptr, &[off], i8_ty, ptr_ty, loc),
                prog_ctx.fallback_val,
            )
        };
        let _ignored = block.append_operation(llvm::store(
            raw,
            b_val,
            b_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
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

/// Packs `digits` `i8` nibbles + `is_neg` into `COMP-3` / `PACKED-DECIMAL` / `COMP-6` destination bytes at `spec.dst_ptr`.
///
/// # Arguments
///
/// * `spec` - Extracted nibbles, sign flag, BCD sign rule, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_pack_nibbles_to_comp3<'ctx, 'b, 'e: 'b>(
    spec: &Comp3PackSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let z8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let c4_8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 4).into(), loc),
        prog_ctx.fallback_val,
    );

    let mut all_nibbles = Vec::with_capacity(spec.nibbles_msb.len() + 2);
    match spec.sign_rule {
        PackedSignRule::UnsignedComp6NoSignNibble => {
            if (spec.nibbles_msb.len() & 1) == 1 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(spec.nibbles_msb);
        }
        PackedSignRule::UnsignedStandardF => {
            if (spec.nibbles_msb.len() & 1) == 0 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(spec.nibbles_msb);
            let f_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
                prog_ctx.fallback_val,
            );
            all_nibbles.push(f_nib);
        }
        PackedSignRule::SignedStandard => {
            if (spec.nibbles_msb.len() & 1) == 0 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(spec.nibbles_msb);
            let c_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0C).into(), loc),
                prog_ctx.fallback_val,
            );
            let d_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0D).into(), loc),
                prog_ctx.fallback_val,
            );
            let s_nib = append_val(
                block,
                arith::select(spec.is_neg, d_nib, c_nib, loc),
                prog_ctx.fallback_val,
            );
            all_nibbles.push(s_nib);
        }
    }

    let pairs = all_nibbles.as_chunks::<2>().0;
    let mut packed_bytes = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        let hi_sh = append_val(block, arith::shli(hi, c4_8, loc), prog_ctx.fallback_val);
        let packed_b = append_val(block, arith::ori(hi_sh, lo, loc), prog_ctx.fallback_val);
        packed_bytes.push(packed_b);
    }
    emit_store_bytes_simd(&packed_bytes, spec.dst_ptr, block, prog_ctx, state, loc);
}

/// Packs `digits` `i8` nibbles (`0..=9`) as ASCII `'0'..'9'` bytes into `dst_ptr`.
///
/// # Arguments
///
/// * `nibbles_msb` - Extracted `0..=9` `i8` nibbles from most-significant to least-significant.
/// * `dst_ptr` - Destination storage pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_pack_nibbles_to_unsigned_zoned_ascii<'ctx, 'b, 'e: 'b>(
    nibbles_msb: &[Value<'ctx, 'b>],
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let zero_asc = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(b'0')).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let asc_bytes: Vec<Value<'ctx, 'b>> = nibbles_msb
        .iter()
        .map(|&nib| {
            append_val(
                block,
                arith::addi(nib, zero_asc, loc),
                prog_ctx.fallback_val,
            )
        })
        .collect();
    emit_store_bytes_simd(&asc_bytes, dst_ptr, block, prog_ctx, state, loc);
}

/// Loads one byte at `ptr + byte_idx`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_idx` - Zero-based byte offset.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_byte_at<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_idx: usize,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let b_ptr = if byte_idx == 0 {
        ptr
    } else {
        let off = emit_i64(
            i64::try_from(byte_idx).unwrap_or(0),
            block,
            prog_ctx,
            state,
            loc,
        );
        append_val(
            block,
            llvm::get_element_ptr_dynamic(raw, ptr, &[off], i8_ty, ptr_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    append_val(
        block,
        llvm::load(raw, b_ptr, i8_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    )
}

/// Clamps the low nibble (`b & 0x0F`) of `b` into `0..=9` (`nib >= 10 ? nib - 10 : nib`).
///
/// # Arguments
///
/// * `b` - Raw `i8` byte.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_clamp_low_nibble_i8<'ctx, 'b, 'e: 'b>(
    b: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let c15_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
        prog_ctx.fallback_val,
    );
    let c10_i8 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, 10).into(), loc),
        prog_ctx.fallback_val,
    );
    let nib = append_val(block, arith::andi(b, c15_i8, loc), prog_ctx.fallback_val);
    let ge10 = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, nib, c10_i8, loc),
        prog_ctx.fallback_val,
    );
    let sub10 = append_val(block, arith::subi(nib, c10_i8, loc), prog_ctx.fallback_val);
    append_val(
        block,
        arith::select(ge10, sub10, nib, loc),
        prog_ctx.fallback_val,
    )
}

/// Loads a plain ASCII (`'0'..'9'`/`' '`) or EBCDIC (`0xF0..0xF9`/`0x40`) digit byte at `ptr + byte_idx` and zero-extends to `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_idx` - Zero-based byte offset.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_plain_zoned_limb<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_idx: usize,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
    let b = emit_load_byte_at(ptr, byte_idx, block, prog_ctx, state, loc);
    let dig8 = emit_clamp_low_nibble_i8(b, block, prog_ctx, state, loc);
    append_val(
        block,
        arith::extui(dig8, out_ty, loc),
        prog_ctx.fallback_val,
    )
}

/// Branchlessly decodes an EBCDIC (`0xC0..0xC9`, `0xD0..0xD9`, `0xB0..0xB9`, `0xF0..0xF9`) overpunch byte.
///
/// # Arguments
///
/// * `b` - Loaded `i8` byte.
/// * `base_nib` - Clamped `0..=9` low nibble (`i8`).
/// * `out_ty` - Target integer SSA type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_decode_ebcdic_overpunch<'ctx, 'b, 'e: 'b>(
    b: Value<'ctx, 'b>,
    base_nib: Value<'ctx, 'b>,
    out_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let mask_f0 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, -16).into(), loc),
        prog_ctx.fallback_val,
    );
    let ebcdic_neg_std = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, -48).into(), loc),
        prog_ctx.fallback_val,
    );
    let ebcdic_neg_alt = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i8_ty, -80).into(), loc),
        prog_ctx.fallback_val,
    );
    let hi_zone = append_val(block, arith::andi(b, mask_f0, loc), prog_ctx.fallback_val);
    let match_std = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, hi_zone, ebcdic_neg_std, loc),
        prog_ctx.fallback_val,
    );
    let match_alt = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, hi_zone, ebcdic_neg_alt, loc),
        prog_ctx.fallback_val,
    );
    let is_neg = append_val(
        block,
        arith::ori(match_std, match_alt, loc),
        prog_ctx.fallback_val,
    );
    let limb = append_val(
        block,
        arith::extui(base_nib, out_ty, loc),
        prog_ctx.fallback_val,
    );
    (limb, is_neg)
}

/// Branchlessly decodes an ASCII (`'0'..'9'`, `'p'..'y'`, `'{'`/`'A'..'I'`, `'}'`/`'J'..'R'`) overpunch byte.
///
/// # Arguments
///
/// * `b` - Loaded `i8` byte.
/// * `base_nib` - Clamped `0..=9` low nibble (`i8`).
/// * `out_ty` - Target integer SSA type.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_decode_ascii_overpunch<'ctx, 'b, 'e: 'b>(
    b: Value<'ctx, 'b>,
    base_nib: Value<'ctx, 'b>,
    out_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i8_const = |byte_val: u8| -> Value<'ctx, 'b> {
        append_val(
            block,
            arith::constant(
                raw,
                IntegerAttribute::new(i8_ty, i64::from(byte_val)).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        )
    };
    let ch_j = i8_const(b'J');
    let ch_p = i8_const(b'p');
    let open_curly = i8_const(b'{');
    let close_curly = i8_const(b'}');
    let c0_i8 = i8_const(0);
    let c1_i8 = i8_const(1);
    let c8_i8 = i8_const(8);
    let c9_i8 = i8_const(9);

    let sub_j = append_val(block, arith::subi(b, ch_j, loc), prog_ctx.fallback_val);
    let in_jr = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ule, sub_j, c8_i8, loc),
        prog_ctx.fallback_val,
    );
    let jr_dig = append_val(block, arith::addi(sub_j, c1_i8, loc), prog_ctx.fallback_val);

    let sub_p = append_val(block, arith::subi(b, ch_p, loc), prog_ctx.fallback_val);
    let in_py = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ule, sub_p, c9_i8, loc),
        prog_ctx.fallback_val,
    );
    let hit_open = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, b, open_curly, loc),
        prog_ctx.fallback_val,
    );
    let hit_close = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, b, close_curly, loc),
        prog_ctx.fallback_val,
    );
    let any_curly = append_val(
        block,
        arith::ori(hit_open, hit_close, loc),
        prog_ctx.fallback_val,
    );

    let d1 = append_val(
        block,
        arith::select(in_jr, jr_dig, base_nib, loc),
        prog_ctx.fallback_val,
    );
    let dig8 = append_val(
        block,
        arith::select(any_curly, c0_i8, d1, loc),
        prog_ctx.fallback_val,
    );
    let neg_jp = append_val(block, arith::ori(in_jr, in_py, loc), prog_ctx.fallback_val);
    let is_neg = append_val(
        block,
        arith::ori(neg_jp, hit_close, loc),
        prog_ctx.fallback_val,
    );
    let limb = append_val(
        block,
        arith::extui(dig8, out_ty, loc),
        prog_ctx.fallback_val,
    );
    (limb, is_neg)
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

/// Branchlessly decodes an ASCII or EBCDIC overpunch byte at `spec.ptr + spec.byte_idx` into `(digit_limb, raw_is_neg)`.
///
/// # Arguments
///
/// * `spec` - Base pointer, byte offset, overpunch dialect, and target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_decode_overpunch_limb<'ctx, 'b, 'e: 'b>(
    spec: &OverpunchLimbDecodeSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), spec.out_w.bit_width()).into();
    let b = emit_load_byte_at(spec.ptr, spec.byte_idx, block, prog_ctx, state, loc);
    let base_nib = emit_clamp_low_nibble_i8(b, block, prog_ctx, state, loc);
    if spec.dialect == OverpunchDialect::EbcdicIbm {
        emit_decode_ebcdic_overpunch(b, base_nib, out_ty, block, prog_ctx, state, loc)
    } else {
        emit_decode_ascii_overpunch(b, base_nib, out_ty, block, prog_ctx, state, loc)
    }
}

/// Decodes a `SIGN IS SEPARATE` sign byte (`'-'` `0x2D` ASCII or `0x60` EBCDIC) into an `i1` negative flag.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `sign_idx` - Zero-based byte offset of the separate sign character.
/// * `dialect` - Active [`OverpunchDialect`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_decode_separate_sign_bit<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    sign_idx: usize,
    dialect: OverpunchDialect,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let (_, minus_u8) = dialect.separate_sign_bytes();
    let sign_b = emit_load_byte_at(ptr, sign_idx, block, prog_ctx, state, loc);
    let minus_c = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(minus_u8)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, sign_b, minus_c, loc),
        prog_ctx.fallback_val,
    )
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

/// Unpacks a signed or EBCDIC `USAGE DISPLAY` (`ZonedDisplay`) field into `(signed_val, raw_is_neg, out_w)`.
///
/// # Arguments
///
/// * `spec` - Source storage pointer and zoned layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_zoned_display<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if spec.digits.get() <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state
        .decimal_policy
        .should_outline_codec_digits(spec.digits.get())
    {
        let raw = state.ctx.raw();
        let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let key = OutlinedDecimalHelperKey::UnpackZonedDisplay {
            digits: spec.digits,
            sign: spec.sign,
            dialect: spec.dialect,
        };
        let res = emit_call_outlined_decimal_helper(
            key,
            &[spec.ptr],
            &[out_ty, i1_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        let neg = res.get(1).copied().unwrap_or(prog_ctx.fallback_val);
        return (val, neg, out_w);
    }
    emit_unpack_zoned_display_inline(spec, block, prog_ctx, state, loc)
}

/// Appends plain-digit zoned limbs for `spec.ptr[start_off .. start_off + count]` into `limbs`.
///
/// # Arguments
///
/// * `spec` - Source pointer and zoned layout parameters.
/// * `window_meta` - `(start_off, count, out_w)` plain-digit window and output width.
/// * `limbs` - Mutable `(limb_val, digit_span)` accumulator list.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn append_zoned_plain_slice<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    window_meta: (usize, usize, FastNumericWidth),
    limbs: &mut Vec<(Value<'ctx, 'b>, u8)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (start_off, count, out_w) = window_meta;
    append_plain_zoned_limbs_simd(
        &PlainZonedWindowSpec {
            ptr: spec.ptr,
            start_off,
            count,
            out_w,
        },
        limbs,
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Decodes one overpunch digit byte at `spec.ptr + byte_idx` into `(digit_limb, raw_is_neg)`.
///
/// # Arguments
///
/// * `spec` - Source pointer and zoned layout parameters.
/// * `meta` - `(byte_idx, out_w)` sign-bearing byte offset and output width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn decode_zoned_overpunch_at<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    meta: (usize, FastNumericWidth),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (byte_idx, out_w) = meta;
    emit_decode_overpunch_limb(
        &OverpunchLimbDecodeSpec {
            ptr: spec.ptr,
            byte_idx,
            dialect: spec.dialect,
            out_w,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Decodes digit limbs and any embedded overpunch sign bit for an inline `ZonedDisplay` unpack.
///
/// # Arguments
///
/// * `spec` - Source storage pointer and zoned layout parameters.
/// * `out_w` - Target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn collect_zoned_display_limbs<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Vec<(Value<'ctx, 'b>, u8)>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let d_cnt = usize::from(spec.digits.get());
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let mut raw_is_neg = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let digit_base = usize::from(spec.sign == NumericSignSpec::SeparateLeading);
    let mut limbs = Vec::with_capacity(d_cnt);
    match spec.sign {
        NumericSignSpec::EmbeddedLeading => {
            let (dig, neg) =
                decode_zoned_overpunch_at(spec, (digit_base, out_w), block, prog_ctx, state, loc);
            raw_is_neg = neg;
            limbs.push((dig, 1));
            append_zoned_plain_slice(
                spec,
                (digit_base + 1, d_cnt.saturating_sub(1), out_w),
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        NumericSignSpec::EmbeddedTrailing => {
            append_zoned_plain_slice(
                spec,
                (digit_base, d_cnt.saturating_sub(1), out_w),
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
            let (dig, neg) = decode_zoned_overpunch_at(
                spec,
                (digit_base + (d_cnt - 1), out_w),
                block,
                prog_ctx,
                state,
                loc,
            );
            raw_is_neg = neg;
            limbs.push((dig, 1));
        }
        NumericSignSpec::Unsigned
        | NumericSignSpec::SeparateLeading
        | NumericSignSpec::SeparateTrailing => {
            append_zoned_plain_slice(
                spec,
                (digit_base, d_cnt, out_w),
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    (limbs, raw_is_neg)
}

/// Emits inline `USAGE DISPLAY` (`ZonedDisplay`) unpacking into `(signed_val, raw_is_neg, out_w)`.
///
/// # Arguments
///
/// * `spec` - Source storage pointer and zoned layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unpack_zoned_display_inline<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayUnpackSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth) {
    let d_cnt = usize::from(spec.digits.get());
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let (limbs, mut raw_is_neg) =
        collect_zoned_display_limbs(spec, out_w, block, prog_ctx, state, loc);
    if matches!(
        spec.sign,
        NumericSignSpec::SeparateLeading | NumericSignSpec::SeparateTrailing
    ) {
        let sign_idx = if spec.sign == NumericSignSpec::SeparateLeading {
            0
        } else {
            d_cnt
        };
        raw_is_neg = emit_decode_separate_sign_bit(
            spec.ptr,
            sign_idx,
            spec.dialect,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let mag = emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc);
    let signed_val =
        emit_branchless_xor_sub_negate(mag, raw_is_neg, out_w, block, prog_ctx, state, loc);
    (signed_val, raw_is_neg, out_w)
}

/// Negates `mag` when `is_neg` (`i1`) is `1` via branchless `(mag ^ sign_mask) - sign_mask`.
///
/// # Arguments
///
/// * `mag` - Unsigned magnitude SSA value.
/// * `is_neg` - `i1` negative sign indicator.
/// * `width` - Integer width of `mag`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_branchless_xor_sub_negate<'ctx, 'b, 'e: 'b>(
    mag: Value<'ctx, 'b>,
    is_neg: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), width.bit_width()).into();
    let sign_mask = append_val(
        block,
        arith::extsi(is_neg, out_ty, loc),
        prog_ctx.fallback_val,
    );
    let xored = append_val(
        block,
        arith::xori(mag, sign_mask, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::subi(xored, sign_mask, loc),
        prog_ctx.fallback_val,
    )
}

/// Branchlessly encodes one digit nibble `nib` (`0..=9`) plus `pack_neg` (`i1`) into an overpunched `i8` byte.
///
/// # Arguments
///
/// * `nib` - Extracted `0..=9` `i8` nibble.
/// * `pack_neg` - `i1` negative sign flag (`true` encodes negative overpunch including `-0`).
/// * `dialect` - Active [`OverpunchDialect`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_encode_overpunch_byte<'ctx, 'b, 'e: 'b>(
    nib: Value<'ctx, 'b>,
    pack_neg: Value<'ctx, 'b>,
    dialect: OverpunchDialect,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let i8_c = |v: i64| -> Value<'ctx, 'b> {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(i8_ty, v).into(), loc),
            prog_ctx.fallback_val,
        )
    };
    match dialect {
        OverpunchDialect::AsciiGnu | OverpunchDialect::MicroFocus => {
            let pos_b = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'0')), loc),
                prog_ctx.fallback_val,
            );
            let neg_b = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'p')), loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::select(pack_neg, neg_b, pos_b, loc),
                prog_ctx.fallback_val,
            )
        }
        OverpunchDialect::Cobol85Standard => {
            let is_z = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Eq, nib, i8_c(0), loc),
                prog_ctx.fallback_val,
            );
            let pos_nz = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'A' - 1)), loc),
                prog_ctx.fallback_val,
            );
            let neg_nz = append_val(
                block,
                arith::addi(nib, i8_c(i64::from(b'J' - 1)), loc),
                prog_ctx.fallback_val,
            );
            let pos_b = append_val(
                block,
                arith::select(is_z, i8_c(i64::from(b'{')), pos_nz, loc),
                prog_ctx.fallback_val,
            );
            let neg_b = append_val(
                block,
                arith::select(is_z, i8_c(i64::from(b'}')), neg_nz, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::select(pack_neg, neg_b, pos_b, loc),
                prog_ctx.fallback_val,
            )
        }
        OverpunchDialect::EbcdicIbm => {
            let pos_b = append_val(
                block,
                arith::ori(nib, i8_c(-64), loc),
                prog_ctx.fallback_val,
            );
            let neg_b = append_val(
                block,
                arith::ori(nib, i8_c(-48), loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::select(pack_neg, neg_b, pos_b, loc),
                prog_ctx.fallback_val,
            )
        }
    }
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

/// Packs `digits` `i8` nibbles (`0..=9`) plus `spec.pack_neg` into a signed or EBCDIC `USAGE DISPLAY` (`ZonedDisplay`) buffer.
///
/// # Arguments
///
/// * `spec` - Extracted nibbles, physical sign flag, zoned layout, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_pack_nibbles_to_zoned_display<'ctx, 'b, 'e: 'b>(
    spec: &ZonedDisplayPackSpec<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let zero_u8 = spec.dialect.zero_digit_byte();
    let zero_ch = append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(zero_u8)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let make_sep_sign = || -> Value<'ctx, 'b> {
        let (plus_u8, minus_u8) = spec.dialect.separate_sign_bytes();
        let plus_c = append_val(
            block,
            arith::constant(
                raw,
                IntegerAttribute::new(i8_ty, i64::from(plus_u8)).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        );
        let minus_c = append_val(
            block,
            arith::constant(
                raw,
                IntegerAttribute::new(i8_ty, i64::from(minus_u8)).into(),
                loc,
            ),
            prog_ctx.fallback_val,
        );
        append_val(
            block,
            arith::select(spec.pack_neg, minus_c, plus_c, loc),
            prog_ctx.fallback_val,
        )
    };

    let last_idx = spec.nibbles_msb.len() - 1;
    let mut out_bytes = Vec::with_capacity(spec.nibbles_msb.len() + 1);
    if spec.sign == NumericSignSpec::SeparateLeading {
        out_bytes.push(make_sep_sign());
    }
    for (idx, &nib) in spec.nibbles_msb.iter().enumerate() {
        let byte_val = match spec.sign {
            NumericSignSpec::EmbeddedLeading if idx == 0 => emit_encode_overpunch_byte(
                nib,
                spec.pack_neg,
                spec.dialect,
                block,
                prog_ctx,
                state,
                loc,
            ),
            NumericSignSpec::EmbeddedTrailing if idx == last_idx => emit_encode_overpunch_byte(
                nib,
                spec.pack_neg,
                spec.dialect,
                block,
                prog_ctx,
                state,
                loc,
            ),
            _ => append_val(block, arith::addi(nib, zero_ch, loc), prog_ctx.fallback_val),
        };
        out_bytes.push(byte_val);
    }
    if spec.sign == NumericSignSpec::SeparateTrailing {
        out_bytes.push(make_sep_sign());
    }
    emit_store_bytes_simd(&out_bytes, spec.dst_ptr, block, prog_ctx, state, loc);
}

/// Emits a signed `i128` fixed-point mantissa constant at `target_width`.
///
/// # Arguments
///
/// * `mantissa` - Signed unscaled `i128` constant value.
/// * `target_width` - Target SSA `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_fast_decimal_const<'ctx, 'b, 'e: 'b>(
    mantissa: i128,
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let mag = mantissa.unsigned_abs();
    let lo = u64::try_from(mag & u128::from(u64::MAX)).unwrap_or(0);
    let hi = u64::try_from(mag >> 64).unwrap_or(0);
    let pos_v = emit_uint256_const(
        Uint256::from_limbs([lo, hi, 0, 0]),
        target_width,
        block,
        prog_ctx,
        state,
        loc,
    );
    if mantissa < 0 {
        let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
        append_val(block, arith::subi(z, pos_v, loc), prog_ctx.fallback_val)
    } else {
        pos_v
    }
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

/// Evaluates a `FastDecimalExpr::Load` leaf using `bb_cache`, hoisted loop slots, or memory unpacking.
///
/// # Arguments
///
/// * `req` - Leaf place, codec, scale, and target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if place view lowering fails.
fn eval_fast_decimal_load_expr<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalLoadExprReq<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    if req.place.subscripts.is_empty() {
        if let Some(cached) = bb_cache.get_matching(req.place.item, req.scale) {
            return Ok(coerce_signed_width(
                cached.signed_val,
                cached.width,
                req.target_width,
                block,
                prog_ctx,
                state,
                loc,
            ));
        }
        if let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&req.place.item)
            .copied()
            .filter(|h| h.scale == req.scale)
        {
            let slot_ty: Type<'ctx> = IntegerType::new(raw, hoisted.width.bit_width()).into();
            let slot_val = append_val(
                block,
                llvm::load(
                    raw,
                    hoisted.val_slot,
                    slot_ty,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ),
                prog_ctx.fallback_val,
            );
            return Ok(coerce_signed_width(
                slot_val,
                hoisted.width,
                req.target_width,
                block,
                prog_ctx,
                state,
                loc,
            ));
        }
    }
    let pv = lower_place_view_ok(req.place, block, prog_ctx, state);
    let (val, _) = emit_load_fast_decimal_from_ptr(
        pv.ptr,
        req.kind,
        req.target_width,
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(val, state)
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

/// Evaluates a `FastDecimalExpr::AddSub` node at `req.target_width`.
///
/// # Arguments
///
/// * `req` - Operator kind, operands, scale alignment, and target width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation fails.
fn eval_fast_decimal_add_sub_expr<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalAddSubExprReq<'_, '_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let mut lv = eval_fast_decimal_expr_ok(
        req.lhs,
        req.target_width,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    let mut rv = eval_fast_decimal_expr_ok(
        req.rhs,
        req.target_width,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    if req.align.lhs_scale_up > 0 {
        let f = emit_pow10_const(
            req.align.lhs_scale_up,
            req.target_width,
            block,
            prog_ctx,
            state,
            loc,
        );
        lv = append_val(block, arith::muli(lv, f, loc), prog_ctx.fallback_val);
    }
    if req.align.rhs_scale_up > 0 {
        let f = emit_pow10_const(
            req.align.rhs_scale_up,
            req.target_width,
            block,
            prog_ctx,
            state,
            loc,
        );
        rv = append_val(block, arith::muli(rv, f, loc), prog_ctx.fallback_val);
    }
    let op = match req.kind {
        AddSubKind::Add => arith::addi(lv, rv, loc),
        AddSubKind::Sub => arith::subi(lv, rv, loc),
    };
    finish_ok(append_val(block, op, prog_ctx.fallback_val), state)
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

/// Evaluates a `FastDecimalExpr::IntModRem` node (`FUNCTION MOD` / `FUNCTION REM`) via `i64` fast integer lowering.
///
/// # Arguments
///
/// * `req` - Modulo semantics, dividend/divisor expressions, and target width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand or integer modulo lowering fails.
fn eval_fast_decimal_mod_rem_expr<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalModRemExprReq<'_, '_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let i64_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 64).into();
    let lv = eval_fast_decimal_expr_ok(
        req.dividend,
        FastNumericWidth::Bits64,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    let rv = eval_fast_decimal_expr_ok(
        req.divisor,
        FastNumericWidth::Bits64,
        bb_cache,
        block,
        prog_ctx,
        state,
        loc,
    );
    let fb = prog_ctx.fallback_val;
    let rem64 = keep_ok(
        emit_fast_int_mod_rem(
            &FastIntModRemSpec {
                operands: (lv, rv),
                semantics: req.semantics,
                ec_opt: None,
                width: FastIntWidth::I64,
                int_ty: i64_ty,
            },
            block,
            prog_ctx,
            state,
            loc,
        ),
        fb,
        state,
    );
    finish_ok(
        coerce_signed_width(
            rem64,
            FastNumericWidth::Bits64,
            req.target_width,
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    )
}

/// Evaluates a `FastDecimalExpr::Neg` node (`0 - inner`) at `target_width`.
///
/// # Arguments
///
/// * `inner` - Negated operand expression.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation fails.
fn eval_fast_decimal_neg_expr<'ctx, 'b, 'e: 'b>(
    inner: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let v = eval_fast_decimal_expr_ok(inner, target_width, bb_cache, block, prog_ctx, state, loc);
    let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
    finish_ok(
        append_val(block, arith::subi(z, v, loc), prog_ctx.fallback_val),
        state,
    )
}

/// Evaluates a `FastDecimalExpr::Mul` node (`lhs * rhs`) at `target_width`.
///
/// # Arguments
///
/// * `operands` - `(lhs, rhs)` factor expressions.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if factor evaluation fails.
fn eval_fast_decimal_mul_expr<'ctx, 'b, 'e: 'b>(
    operands: (&FastDecimalExpr<'_>, &FastDecimalExpr<'_>),
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let (lhs, rhs) = operands;
    let lv = eval_fast_decimal_expr_ok(lhs, target_width, bb_cache, block, prog_ctx, state, loc);
    let rv = eval_fast_decimal_expr_ok(rhs, target_width, bb_cache, block, prog_ctx, state, loc);
    finish_ok(
        append_val(block, arith::muli(lv, rv, loc), prog_ctx.fallback_val),
        state,
    )
}

/// Evaluates a `FastDecimalExpr` into a signed SSA integer at `target_width` (`i64`, `i128`, or `i256`).
///
/// # Arguments
///
/// * `expr` - Verified fixed-point expression tree.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if place view lowering fails.
pub(crate) fn eval_fast_decimal_expr<'ctx, 'b, 'e: 'b>(
    expr: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match expr {
        FastDecimalExpr::Const { mantissa, .. } => Ok(emit_fast_decimal_const(
            *mantissa,
            target_width,
            block,
            prog_ctx,
            state,
            loc,
        )),
        FastDecimalExpr::Load {
            place, kind, scale, ..
        } => eval_fast_decimal_load_expr(
            &FastDecimalLoadExprReq {
                place,
                kind: *kind,
                scale: *scale,
                target_width,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalExpr::Neg { inner, .. } => {
            eval_fast_decimal_neg_expr(inner, target_width, bb_cache, block, prog_ctx, state, loc)
        }
        FastDecimalExpr::AddSub {
            kind,
            lhs,
            rhs,
            align,
        } => eval_fast_decimal_add_sub_expr(
            &FastDecimalAddSubExprReq {
                kind: *kind,
                lhs,
                rhs,
                align: *align,
                target_width,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalExpr::Mul { lhs, rhs, .. } => eval_fast_decimal_mul_expr(
            (lhs, rhs),
            target_width,
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalExpr::IntModRem {
            semantics,
            dividend,
            divisor,
            ..
        } => eval_fast_decimal_mod_rem_expr(
            &FastDecimalModRemExprReq {
                semantics: *semantics,
                dividend,
                divisor,
                target_width,
            },
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
    }
}

/// Evaluates [`eval_fast_decimal_expr`], deferring any error into `state.deferred_error`.
///
/// # Arguments
///
/// * `expr` - Verified fixed-point expression tree.
/// * `target_width` - Target SSA width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn eval_fast_decimal_expr_ok<'ctx, 'b, 'e: 'b>(
    expr: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let fb = prog_ctx.fallback_val;
    keep_ok(
        eval_fast_decimal_expr(expr, target_width, bb_cache, block, prog_ctx, state, loc),
        fb,
        state,
    )
}

/// Emits unsigned `(q_mag, r_mag)` for `num_mag / safe_den` at `width` (using `u128` fast dispatch when `width == Bits256` and operands fit in `u128`).
///
/// # Arguments
///
/// * `num_mag` - Unsigned numerator at `width`.
/// * `safe_den` - Strictly positive unsigned denominator (`>= 1`) at `width`.
/// * `width` - Evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unsigned_div_rem<'ctx, 'b, 'e: 'b>(
    num_mag: Value<'ctx, 'b>,
    safe_den: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    emit_unsigned_div_rem_inline(num_mag, safe_den, width, block, prog_ctx, state, loc)
}

/// Emits inline unsigned `(q_mag, r_mag)` for `num_mag / safe_den` at `width`.
///
/// # Arguments
///
/// * `num_mag` - Unsigned numerator at `width`.
/// * `safe_den` - Strictly positive unsigned denominator (`>= 1`) at `width`.
/// * `width` - Evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_unsigned_div_rem_inline<'ctx, 'b, 'e: 'b>(
    num_mag: Value<'ctx, 'b>,
    safe_den: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let q_mag = if width == FastNumericWidth::Bits256 {
        let i256_ty: Type<'ctx> = IntegerType::new(raw, 256).into();
        let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
        let u128_max = emit_uint256_const(
            Uint256::from_limbs([u64::MAX, u64::MAX, 0, 0]),
            FastNumericWidth::Bits256,
            block,
            prog_ctx,
            state,
            loc,
        );
        let both_or = append_val(
            block,
            arith::ori(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        );
        let fits_128 = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ule, both_or, u128_max, loc),
            prog_ctx.fallback_val,
        );

        let then_reg = Region::new();
        let then_blk = then_reg.append_block(Block::new(&[]));
        let n128 = append_val(
            &then_blk,
            arith::trunci(num_mag, i128_ty, loc),
            prog_ctx.fallback_val,
        );
        let d128 = append_val(
            &then_blk,
            arith::trunci(safe_den, i128_ty, loc),
            prog_ctx.fallback_val,
        );
        let q128 = append_val(
            &then_blk,
            arith::divui(n128, d128, loc),
            prog_ctx.fallback_val,
        );
        let q128_ext = append_val(
            &then_blk,
            arith::extui(q128, i256_ty, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = then_blk.append_operation(scf::r#yield(&[q128_ext], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let q256 = append_val(
            &else_blk,
            arith::divui(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        );
        let _ignored = else_blk.append_operation(scf::r#yield(&[q256], loc));

        append_val(
            block,
            scf::r#if(fits_128, &[i256_ty], then_reg, else_reg, loc),
            prog_ctx.fallback_val,
        )
    } else {
        append_val(
            block,
            arith::divui(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        )
    };
    let prod = append_val(
        block,
        arith::muli(q_mag, safe_den, loc),
        prog_ctx.fallback_val,
    );
    let r_mag = append_val(
        block,
        arith::subi(num_mag, prod, loc),
        prog_ctx.fallback_val,
    );
    (q_mag, r_mag)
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

/// Emits the `i1` increment predicate for ISO `NEAREST-EVEN` (banker's) rounding.
///
/// # Arguments
///
/// * `spec` - Quotient, remainder, divisor, and evaluation `FastNumericWidth`.
/// * `rem_preds` - `(rem_nz, z_w)` non-zero remainder `i1` predicate and zero constant at `spec.width`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_nearest_even_increment_cond<'ctx, 'b, 'e: 'b>(
    spec: &IsoRoundingSpec<'ctx, 'b>,
    rem_preds: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (rem_nz, z_w) = rem_preds;
    let raw = state.ctx.raw();
    let rem_comp = append_val(
        block,
        arith::subi(spec.safe_den, spec.r_mag, loc),
        prog_ctx.fallback_val,
    );
    let gt_half = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ugt, spec.r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    let eq_half = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, spec.r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    let one_w = emit_uint256_const(Uint256::ONE, spec.width, block, prog_ctx, state, loc);
    let q_bit = append_val(
        block,
        arith::andi(spec.q_mag, one_w, loc),
        prog_ctx.fallback_val,
    );
    let q_odd = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, q_bit, z_w, loc),
        prog_ctx.fallback_val,
    );
    let tie_odd = append_val(
        block,
        arith::andi(eq_half, q_odd, loc),
        prog_ctx.fallback_val,
    );
    let half_cond = append_val(
        block,
        arith::ori(gt_half, tie_odd, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::andi(rem_nz, half_cond, loc),
        prog_ctx.fallback_val,
    )
}

/// Emits `rem_nz && cmpi(pred, r_mag, safe_den - r_mag)` for `NEAREST-AWAY-FROM-ZERO` / `NEAREST-TOWARD-ZERO`.
///
/// # Arguments
///
/// * `spec` - Quotient, remainder, and divisor at `spec.width`.
/// * `rem_nz` - `i1` predicate indicating `spec.r_mag != 0`.
/// * `pred` - Unsigned comparison predicate (`Uge` or `Ugt`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_halfway_rounding_cond<'ctx, 'b, 'e: 'b>(
    spec: &IsoRoundingSpec<'ctx, 'b>,
    rem_nz: Value<'ctx, 'b>,
    pred: CmpiPredicate,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let rem_comp = append_val(
        block,
        arith::subi(spec.safe_den, spec.r_mag, loc),
        prog_ctx.fallback_val,
    );
    let cmp_half = append_val(
        block,
        arith::cmpi(state.ctx.raw(), pred, spec.r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::andi(rem_nz, cmp_half, loc),
        prog_ctx.fallback_val,
    )
}

/// Applies all 8 ISO/IEC 1989:2023 `HirRounding` modes to `spec`, returning `(rounded_mag, prohibited_err_i1)`.
///
/// # Arguments
///
/// * `spec` - Unsigned quotient/remainder/divisor, algebraic sign, rounding mode, and width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_apply_iso_rounding<'ctx, 'b, 'e: 'b>(
    spec: &IsoRoundingSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let work_ty: Type<'ctx> = IntegerType::new(raw, spec.width.bit_width()).into();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let true_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );
    let z_w = emit_uint256_const(Uint256::ZERO, spec.width, block, prog_ctx, state, loc);
    let rem_nz = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, spec.r_mag, z_w, loc),
        prog_ctx.fallback_val,
    );

    let inc_i1 = match spec.rounding {
        HirRounding::Truncate => return (spec.q_mag, false_i1),
        HirRounding::Prohibited => return (spec.q_mag, rem_nz),
        HirRounding::AwayFromZero => rem_nz,
        HirRounding::TowardGreater => {
            let is_pos = append_val(
                block,
                arith::xori(spec.true_neg, true_i1, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::andi(rem_nz, is_pos, loc),
                prog_ctx.fallback_val,
            )
        }
        HirRounding::TowardLesser => append_val(
            block,
            arith::andi(rem_nz, spec.true_neg, loc),
            prog_ctx.fallback_val,
        ),
        HirRounding::NearestAwayFromZero => emit_halfway_rounding_cond(
            spec,
            rem_nz,
            CmpiPredicate::Uge,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirRounding::NearestTowardZero => emit_halfway_rounding_cond(
            spec,
            rem_nz,
            CmpiPredicate::Ugt,
            block,
            prog_ctx,
            state,
            loc,
        ),
        HirRounding::NearestEven => {
            emit_nearest_even_increment_cond(spec, (rem_nz, z_w), block, prog_ctx, state, loc)
        }
    };
    let inc_w = append_val(
        block,
        arith::extui(inc_i1, work_ty, loc),
        prog_ctx.fallback_val,
    );
    let rounded = append_val(
        block,
        arith::addi(spec.q_mag, inc_w, loc),
        prog_ctx.fallback_val,
    );
    (rounded, false_i1)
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

/// Divides `req.mag` by `10^req.drop` and applies `req.rounding`, outlining wide divisions under `FastDecimalLoweringPolicy`.
///
/// # Arguments
///
/// * `req` - Magnitude, sign, drop exponent, rounding mode, and width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_rescale_down_expr_mag<'ctx, 'b, 'e: 'b>(
    req: &RescaleDownMagReq<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let w = req.width;
    if w != FastNumericWidth::Bits64
        && state
            .decimal_policy
            .should_outline_digits(w.max_safe_digits())
    {
        let w_ty: Type<'ctx> = IntegerType::new(raw, w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let res = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::UdivRemPow10Rounded {
                width: w,
                exp: req.drop,
                rounding: req.rounding,
            },
            &[req.mag, req.is_neg],
            &[w_ty, i1_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let rounded = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        let proh = res.get(1).copied().unwrap_or(req.false_i1);
        return (rounded, proh);
    }
    let den = emit_pow10_const(req.drop, w, block, prog_ctx, state, loc);
    let (q_mag, r_mag) = if w == FastNumericWidth::Bits128 {
        emit_udiv_rem_u128_by_pow10(req.mag, req.drop, block, prog_ctx, state, loc)
    } else {
        emit_unsigned_div_rem(req.mag, den, w, block, prog_ctx, state, loc)
    };
    emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den: den,
            true_neg: req.is_neg,
            rounding: req.rounding,
            width: w,
        },
        block,
        prog_ctx,
        state,
        loc,
    )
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

/// Evaluates `FastDecimalRhs::Expr` and rescales/rounds to `req.dst_scale`.
///
/// # Arguments
///
/// * `req` - Expression, evaluation width, destination scale, and rounding mode.
/// * `false_i1` - `i1` `false` constant.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn eval_and_round_expr_rhs<'ctx, 'b, 'e: 'b>(
    req: &ScaledExprRhsReq<'_, '_>,
    false_i1: Value<'ctx, 'b>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> EvaluatedPlanRhs<'ctx, 'b> {
    let w = req.eval_width;
    let raw_v = eval_fast_decimal_expr_ok(req.expr, w, bb_cache, block, prog_ctx, state, loc);
    let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
    let is_neg = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Slt, raw_v, z_w, loc),
        prog_ctx.fallback_val,
    );
    let neg_v = append_val(block, arith::subi(z_w, raw_v, loc), prog_ctx.fallback_val);
    let mag = append_val(
        block,
        arith::select(is_neg, neg_v, raw_v, loc),
        prog_ctx.fallback_val,
    );
    let (es, _) = req.expr.scale_and_digits();
    let diff = i32::from(req.dst_scale) - i32::from(es);
    match diff.cmp(&0) {
        core::cmp::Ordering::Equal => EvaluatedPlanRhs {
            rounded_mag: mag,
            true_neg: is_neg,
            div_zero: false_i1,
            proh_err: false_i1,
            eval_w: w,
        },
        core::cmp::Ordering::Greater => {
            let up = u8::try_from(diff).unwrap_or(0);
            let f = emit_pow10_const(up, w, block, prog_ctx, state, loc);
            let scaled = append_val(block, arith::muli(mag, f, loc), prog_ctx.fallback_val);
            EvaluatedPlanRhs {
                rounded_mag: scaled,
                true_neg: is_neg,
                div_zero: false_i1,
                proh_err: false_i1,
                eval_w: w,
            }
        }
        core::cmp::Ordering::Less => {
            let drop = u8::try_from(-diff).unwrap_or(0);
            let (rounded, proh) = emit_rescale_down_expr_mag(
                &RescaleDownMagReq {
                    mag,
                    is_neg,
                    false_i1,
                    drop,
                    rounding: req.rounding,
                    width: w,
                },
                block,
                prog_ctx,
                state,
                loc,
            );
            EvaluatedPlanRhs {
                rounded_mag: rounded,
                true_neg: is_neg,
                div_zero: false_i1,
                proh_err: proh,
                eval_w: w,
            }
        }
    }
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

/// Evaluates `dividend` and `divisor`, extracts signs and safe unsigned magnitudes, and applies `scale_shift`.
///
/// # Arguments
///
/// * `req` - Top-level division operands, scale shift, and evaluation width.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_prepare_top_div_operands<'ctx, 'b, 'e: 'b>(
    req: &TopDivRhsReq<'_, '_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let raw = state.ctx.raw();
    let w = req.eval_width;
    let num_s = eval_fast_decimal_expr_ok(req.dividend, w, bb_cache, block, prog_ctx, state, loc);
    let den_s = eval_fast_decimal_expr_ok(req.divisor, w, bb_cache, block, prog_ctx, state, loc);
    let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
    let one_w = emit_uint256_const(Uint256::ONE, w, block, prog_ctx, state, loc);
    let num_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, num_s, z_w, loc),
        prog_ctx.fallback_val,
    );
    let den_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, den_s, z_w, loc),
        prog_ctx.fallback_val,
    );
    let mut num_mag = append_val(
        block,
        arith::select(
            num_neg,
            append_val(block, arith::subi(z_w, num_s, loc), prog_ctx.fallback_val),
            num_s,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let raw_den_mag = append_val(
        block,
        arith::select(
            den_neg,
            append_val(block, arith::subi(z_w, den_s, loc), prog_ctx.fallback_val),
            den_s,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let div_zero = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, raw_den_mag, z_w, loc),
        prog_ctx.fallback_val,
    );
    let mut safe_den = append_val(
        block,
        arith::select(div_zero, one_w, raw_den_mag, loc),
        prog_ctx.fallback_val,
    );
    match req.scale_shift.cmp(&0) {
        core::cmp::Ordering::Equal => {}
        core::cmp::Ordering::Greater => {
            let up = u8::try_from(req.scale_shift).unwrap_or(0);
            let f = emit_pow10_const(up, w, block, prog_ctx, state, loc);
            num_mag = append_val(block, arith::muli(num_mag, f, loc), prog_ctx.fallback_val);
        }
        core::cmp::Ordering::Less => {
            let down = u8::try_from(-req.scale_shift).unwrap_or(0);
            let f = emit_pow10_const(down, w, block, prog_ctx, state, loc);
            safe_den = append_val(block, arith::muli(safe_den, f, loc), prog_ctx.fallback_val);
        }
    }
    let true_neg = append_val(
        block,
        arith::xori(num_neg, den_neg, loc),
        prog_ctx.fallback_val,
    );
    (num_mag, safe_den, true_neg, div_zero)
}

/// Evaluates `FastDecimalRhs::TopDiv` with zero-divisor protection and ISO rounding.
///
/// # Arguments
///
/// * `req` - Top-level division operands, scale shift, evaluation width, and rounding mode.
/// * `false_i1` - `i1` `false` constant.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if dividend or divisor lowering fails.
fn eval_and_round_top_div_rhs<'ctx, 'b, 'e: 'b>(
    req: &TopDivRhsReq<'_, '_>,
    false_i1: Value<'ctx, 'b>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<EvaluatedPlanRhs<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let w = req.eval_width;
    let (num_mag, safe_den, true_neg, div_zero) =
        emit_prepare_top_div_operands(req, bb_cache, block, prog_ctx, state, loc);
    if w != FastNumericWidth::Bits64
        && state
            .decimal_policy
            .should_outline_digits(w.max_safe_digits())
    {
        let w_ty: Type<'ctx> = IntegerType::new(raw, w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let res = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::TopDivRemRounded {
                width: w,
                rounding: req.rounding,
            },
            &[num_mag, safe_den, true_neg],
            &[w_ty, i1_ty],
            block,
            prog_ctx,
            state,
            loc,
        );
        let rounded = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        let proh = res.get(1).copied().unwrap_or(false_i1);
        return Ok(EvaluatedPlanRhs {
            rounded_mag: rounded,
            true_neg,
            div_zero,
            proh_err: proh,
            eval_w: w,
        });
    }
    let (q_mag, r_mag) = emit_unsigned_div_rem(num_mag, safe_den, w, block, prog_ctx, state, loc);
    let (rounded, proh) = emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den,
            true_neg,
            rounding: req.rounding,
            width: w,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok(
        EvaluatedPlanRhs {
            rounded_mag: rounded,
            true_neg,
            div_zero,
            proh_err: proh,
            eval_w: w,
        },
        state,
    )
}

/// Evaluates `plan.rhs` and rescales/rounds to `plan.dst_scale`.
///
/// # Arguments
///
/// * `plan` - Classified `FastDecimalArithPlan`.
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if operand evaluation fails.
fn eval_and_round_plan_rhs<'ctx, 'b, 'e: 'b>(
    plan: &FastDecimalArithPlan<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<EvaluatedPlanRhs<'ctx, 'b>> {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );

    match &plan.rhs {
        FastDecimalRhs::Expr { expr, eval_width } => Ok(eval_and_round_expr_rhs(
            &ScaledExprRhsReq {
                expr,
                eval_width: *eval_width,
                dst_scale: plan.dst_scale,
                rounding: plan.rounding,
            },
            false_i1,
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        )),
        FastDecimalRhs::TopDiv {
            dividend,
            divisor,
            scale_shift,
            eval_width,
        } => eval_and_round_top_div_rhs(
            &TopDivRhsReq {
                dividend,
                divisor,
                scale_shift: *scale_shift,
                eval_width: *eval_width,
                rounding: plan.rounding,
            },
            false_i1,
            bb_cache,
            block,
            prog_ctx,
            state,
            loc,
        ),
    }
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

/// Emits an unsigned `u128` constant widened to `width`.
///
/// # Arguments
///
/// * `mag` - Unsigned 128-bit magnitude.
/// * `width` - Target `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_u128_mag_const<'ctx, 'b, 'e: 'b>(
    mag: u128,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    emit_uint256_const(
        Uint256::from_limbs([
            u64::try_from(mag & u128::from(u64::MAX)).unwrap_or(0),
            u64::try_from(mag >> 64).unwrap_or(0),
            0,
            0,
        ]),
        width,
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Checks hardware min/max bounds for `COMP-5` / `BinaryNoTrunc` destinations and narrows to `spec.store_w`.
///
/// # Arguments
///
/// * `spec` - Rounded magnitude, effective sign, SSA widths, and hardware bounds.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn check_and_wrap_full_binary_store<'ctx, 'b, 'e: 'b>(
    spec: &FullBinaryWrapSpec<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let raw = state.ctx.raw();
    let store_ty: Type<'ctx> = IntegerType::new(raw, spec.store_w.bit_width()).into();
    let (min_i128, max_i128) = hardware_bounds(spec.byte_width, spec.sign).unwrap_or((0, 0));
    let z_eval = emit_uint256_const(Uint256::ZERO, spec.eval_w, block, prog_ctx, state, loc);
    let neg_eval = append_val(
        block,
        arith::subi(z_eval, spec.rounded_mag, loc),
        prog_ctx.fallback_val,
    );
    let signed_eval = append_val(
        block,
        arith::select(spec.eff_neg, neg_eval, spec.rounded_mag, loc),
        prog_ctx.fallback_val,
    );
    let min_pos = emit_u128_mag_const(
        min_i128.unsigned_abs(),
        spec.eval_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let min_c = if min_i128 < 0 {
        append_val(
            block,
            arith::subi(z_eval, min_pos, loc),
            prog_ctx.fallback_val,
        )
    } else {
        min_pos
    };
    let max_c = emit_u128_mag_const(
        max_i128.unsigned_abs(),
        spec.eval_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let lt = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, signed_eval, min_c, loc),
        prog_ctx.fallback_val,
    );
    let gt = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, signed_eval, max_c, loc),
        prog_ctx.fallback_val,
    );
    let ov = append_val(block, arith::ori(lt, gt, loc), prog_ctx.fallback_val);
    let mag_store = if spec.eval_w == spec.store_w {
        spec.rounded_mag
    } else {
        append_val(
            block,
            arith::trunci(spec.rounded_mag, store_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let signed_store = coerce_signed_width(
        signed_eval,
        spec.eval_w,
        spec.store_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    (mag_store, spec.eff_neg, ov, signed_store)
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

/// Computes `rounded_mag % 10^dst_digits` at `eval_w`, outlining `Bits128` modulo under `FastDecimalLoweringPolicy`.
///
/// # Arguments
///
/// * `rounded_mag` - Unsigned rounded magnitude at `eval_w`.
/// * `cap_eval` - `10^dst_digits` constant at `eval_w`.
/// * `wrap_meta` - `(dst_digits, eval_w)` destination digit count and evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_decimal_mod_pow10_wrap<'ctx, 'b, 'e: 'b>(
    rounded_mag: Value<'ctx, 'b>,
    cap_eval: Value<'ctx, 'b>,
    wrap_meta: (u8, FastNumericWidth),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (dst_digits, eval_w) = wrap_meta;
    if eval_w == FastNumericWidth::Bits128 {
        if state.decimal_policy.should_outline_digits(dst_digits) {
            let i128_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 128).into();
            let res = emit_call_outlined_decimal_helper(
                OutlinedDecimalHelperKey::UremPow10U128 { exp: dst_digits },
                &[rounded_mag],
                &[i128_ty],
                block,
                prog_ctx,
                state,
                loc,
            );
            res.first().copied().unwrap_or(prog_ctx.fallback_val)
        } else {
            emit_udiv_rem_u128_by_pow10(rounded_mag, dst_digits, block, prog_ctx, state, loc).1
        }
    } else {
        append_val(
            block,
            arith::remui(rounded_mag, cap_eval, loc),
            prog_ctx.fallback_val,
        )
    }
}

/// Narrows modulo-wrapped `wrapped_eval` to `dst_kind.stored_width()` and computes `(mag_store, final_neg, signed_store)`.
///
/// # Arguments
///
/// * `pre_wrap` - Pre-wrap rounded magnitude, sign, and evaluation width.
/// * `vals` - `(wrapped_eval, false_i1)` modulo-wrapped magnitude at `pre_wrap.eval_w` and `i1` `false`.
/// * `dst_kind` - Target `FastDecimalStoreKind`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn finalize_decimal_wrapped_store<'ctx, 'b, 'e: 'b>(
    pre_wrap: &PreWrapRoundedVal<'ctx, 'b>,
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_kind: FastDecimalStoreKind,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (wrapped_eval, false_i1) = vals;
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    let store_ty: Type<'ctx> = IntegerType::new(raw, store_w.bit_width()).into();
    let mag_store = if pre_wrap.eval_w == store_w {
        wrapped_eval
    } else {
        append_val(
            block,
            arith::trunci(wrapped_eval, store_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let z_store = emit_uint256_const(Uint256::ZERO, store_w, block, prog_ctx, state, loc);
    let final_neg = if dst_kind.signedness() == Signedness::Signed {
        let nz = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, mag_store, z_store, loc),
            prog_ctx.fallback_val,
        );
        append_val(
            block,
            arith::andi(pre_wrap.true_neg, nz, loc),
            prog_ctx.fallback_val,
        )
    } else {
        false_i1
    };
    let neg_store = append_val(
        block,
        arith::subi(z_store, mag_store, loc),
        prog_ctx.fallback_val,
    );
    let signed_store = append_val(
        block,
        arith::select(final_neg, neg_store, mag_store, loc),
        prog_ctx.fallback_val,
    );
    let _ignored = core::hint::black_box(&(pow10_i128));
    (mag_store, final_neg, signed_store)
}

/// Checks target capacity / hardware bounds and computes `(wrapped_mag_at_store_w, final_neg_i1, overflow_i1, signed_at_store_w)`.
///
/// # Arguments
///
/// * `pre_wrap` - Unsigned rounded magnitude, algebraic sign, and evaluation width.
/// * `dst_kind` - Target `FastDecimalStoreKind`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn check_and_wrap_store_value<'ctx, 'b, 'e: 'b>(
    pre_wrap: &PreWrapRoundedVal<'ctx, 'b>,
    dst_kind: FastDecimalStoreKind,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
) {
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );

    if let FastDecimalStoreKind::BinaryNative {
        byte_width,
        sign,
        trunc: TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc,
        ..
    } = dst_kind
    {
        let eff_neg = if sign == Signedness::Signed {
            pre_wrap.true_neg
        } else {
            false_i1
        };
        return check_and_wrap_full_binary_store(
            &FullBinaryWrapSpec {
                rounded_mag: pre_wrap.rounded_mag,
                eff_neg,
                eval_w: pre_wrap.eval_w,
                store_w,
                byte_width,
                sign,
            },
            block,
            prog_ctx,
            state,
            loc,
        );
    }

    let dst_digits = match dst_kind {
        FastDecimalStoreKind::BinaryNative { digits, .. }
        | FastDecimalStoreKind::PackedBcd { digits, .. }
        | FastDecimalStoreKind::UnsignedAsciiZoned { digits, .. }
        | FastDecimalStoreKind::ZonedDisplay { digits, .. } => digits.get(),
    };
    let cap_eval = emit_pow10_const(dst_digits, pre_wrap.eval_w, block, prog_ctx, state, loc);
    let ov = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, pre_wrap.rounded_mag, cap_eval, loc),
        prog_ctx.fallback_val,
    );
    let wrapped_eval = emit_decimal_mod_pow10_wrap(
        pre_wrap.rounded_mag,
        cap_eval,
        (dst_digits, pre_wrap.eval_w),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (mag_store, final_neg, signed_store) = finalize_decimal_wrapped_store(
        pre_wrap,
        (wrapped_eval, false_i1),
        dst_kind,
        block,
        prog_ctx,
        state,
        loc,
    );
    (mag_store, final_neg, ov, signed_store)
}

/// Loads a `BinaryNative` integer at `ptr`, extends to `target_width`, and computes `(signed_val, is_neg)`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `layout` - `(byte_width, sign)` native storage byte width and signedness.
/// * `target_width` - Target SSA `FastNumericWidth`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_binary_native_from_ptr<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    layout: (u8, Signedness),
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (byte_width, sign) = layout;
    let raw = state.ctx.raw();
    let target_ty: Type<'ctx> = IntegerType::new(raw, target_width.bit_width()).into();
    let mem_ty: Type<'ctx> = IntegerType::new(raw, u32::from(byte_width) * 8).into();
    let loaded = append_val(
        block,
        llvm::load(raw, ptr, mem_ty, loc, llvm::LoadStoreOptions::new()),
        prog_ctx.fallback_val,
    );
    let ext = match sign {
        Signedness::Signed => arith::extsi(loaded, target_ty, loc),
        Signedness::Unsigned => arith::extui(loaded, target_ty, loc),
    };
    let v = append_val(block, ext, prog_ctx.fallback_val);
    let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
    let neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, v, z, loc),
        prog_ctx.fallback_val,
    );
    (v, neg)
}

/// Unpacks any `FastDecimalLoadKind` at `ptr` into `(signed_val_at_target_width, raw_is_neg_i1)`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `kind` - Leaf storage codec.
/// * `target_width` - Target SSA width (`Bits64`, `Bits128`, or `Bits256`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_fast_decimal_from_ptr<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    kind: FastDecimalLoadKind,
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    match kind {
        FastDecimalLoadKind::BinaryNative { byte_width, sign } => emit_load_binary_native_from_ptr(
            ptr,
            (byte_width, sign),
            target_width,
            block,
            prog_ctx,
            state,
            loc,
        ),
        FastDecimalLoadKind::PackedBcd {
            byte_len,
            digits,
            sign_rule,
        } => {
            let spec = PackedBcdUnpackSpec {
                ptr,
                byte_len,
                digits,
                sign_rule,
            };
            let (v, w) = emit_unpack_comp3_to_int(&spec, block, prog_ctx, state, loc);
            let coerced = coerce_signed_width(v, w, target_width, block, prog_ctx, state, loc);
            let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
            let neg = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, coerced, z, loc),
                prog_ctx.fallback_val,
            );
            (coerced, neg)
        }
        FastDecimalLoadKind::UnsignedAsciiZoned { byte_len } => {
            let (v, w) =
                emit_unpack_unsigned_zoned_ascii(ptr, byte_len, block, prog_ctx, state, loc);
            let coerced = coerce_signed_width(v, w, target_width, block, prog_ctx, state, loc);
            (coerced, false_i1)
        }
        FastDecimalLoadKind::ZonedDisplay {
            digits,
            sign,
            dialect,
        } => {
            let spec = ZonedDisplayUnpackSpec {
                ptr,
                digits,
                sign,
                dialect,
            };
            let (v, raw_neg, w) = emit_unpack_zoned_display(&spec, block, prog_ctx, state, loc);
            let coerced = coerce_signed_width(v, w, target_width, block, prog_ctx, state, loc);
            (coerced, raw_neg)
        }
    }
}

/// Unpacks `place` at `target_width` returning `(signed_val, raw_is_neg)` to seed a [`HoistedLoopDecimalSlot`].
///
/// # Arguments
///
/// * `place` - Scalar [`HirPlace`] being hoisted.
/// * `kind` - Leaf storage codec.
/// * `target_width` - Hoisted slot width (`Bits64` or `Bits128`).
/// * `block` - Loop preheader insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if place view lowering fails.
pub(crate) fn eval_fast_decimal_load_with_sign<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    kind: FastDecimalLoadKind,
    target_width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    finish_ok(
        emit_load_fast_decimal_from_ptr(pv.ptr, kind, target_width, block, prog_ctx, state, loc),
        state,
    )
}

/// Loads `i1` indicating whether a signed `ZonedDisplay` destination currently holds negative zero (`-0`).
///
/// # Arguments
///
/// * `dst_place` - Destination [`HirPlace`].
/// * `zoned_layout` - `(digits, sign, dialect)` of the destination field.
/// * `dst_ptr` - Destination byte pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_load_zoned_dst_was_neg_zero<'ctx, 'b, 'e: 'b>(
    dst_place: &HirPlace,
    zoned_layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    if dst_place.subscripts.is_empty()
        && let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&dst_place.item)
            .copied()
    {
        let slot_ty: Type<'ctx> = IntegerType::new(raw, hoisted.width.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let cur_v = append_val(
            block,
            llvm::load(
                raw,
                hoisted.val_slot,
                slot_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let cur_neg = append_val(
            block,
            llvm::load(
                raw,
                hoisted.neg_slot,
                i1_ty,
                loc,
                llvm::LoadStoreOptions::new(),
            ),
            prog_ctx.fallback_val,
        );
        let z_h = emit_uint256_const(Uint256::ZERO, hoisted.width, block, prog_ctx, state, loc);
        let cur_is_z = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Eq, cur_v, z_h, loc),
            prog_ctx.fallback_val,
        );
        return append_val(
            block,
            arith::andi(cur_is_z, cur_neg, loc),
            prog_ctx.fallback_val,
        );
    }
    let (digits, sign, dialect) = zoned_layout;
    let (cur_v, raw_neg, w) = emit_unpack_zoned_display(
        &ZonedDisplayUnpackSpec {
            ptr: dst_ptr,
            digits,
            sign,
            dialect,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
    let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
    let cur_is_z = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, cur_v, z_w, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::andi(cur_is_z, raw_neg, loc),
        prog_ctx.fallback_val,
    )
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

/// Resolves the physical sign bit (`pack_neg`) for a destination store, honoring `ZonedZeroSignPolicy`
/// on signed `ZonedDisplay` targets (`-0` on high-order modulo truncation and in-place `-0` preservation).
///
/// # Arguments
///
/// * `req` - Arithmetic plan, pre-wrap rounded value, algebraic sign, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_resolve_store_pack_neg<'ctx, 'b, 'e: 'b>(
    req: &StorePackNegReq<'_, '_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let FastDecimalStoreKind::ZonedDisplay {
        digits,
        sign,
        dialect,
    } = req.plan.dst_kind
    else {
        return req.alg_neg;
    };
    if sign == NumericSignSpec::Unsigned
        || req.plan.zero_sign_policy == ZonedZeroSignPolicy::MovePositiveZero
    {
        return req.alg_neg;
    }
    let raw = state.ctx.raw();
    let z_eval = emit_uint256_const(
        Uint256::ZERO,
        req.pre_wrap.eval_w,
        block,
        prog_ctx,
        state,
        loc,
    );
    let rounded_nz = append_val(
        block,
        arith::cmpi(
            raw,
            CmpiPredicate::Ne,
            req.pre_wrap.rounded_mag,
            z_eval,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let mod_neg = append_val(
        block,
        arith::andi(req.pre_wrap.true_neg, rounded_nz, loc),
        prog_ctx.fallback_val,
    );
    if req.plan.zero_sign_policy != ZonedZeroSignPolicy::ArithPreserveExistingNegZero {
        return mod_neg;
    }
    let rounded_is_z = append_val(
        block,
        arith::cmpi(
            raw,
            CmpiPredicate::Eq,
            req.pre_wrap.rounded_mag,
            z_eval,
            loc,
        ),
        prog_ctx.fallback_val,
    );
    let was_nz = emit_load_zoned_dst_was_neg_zero(
        req.plan.dst_place,
        (digits, sign, dialect),
        req.dst_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
    let pres_neg = append_val(
        block,
        arith::andi(rounded_is_z, was_nz, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::ori(mod_neg, pres_neg, loc),
        prog_ctx.fallback_val,
    )
}

/// Stores a `BinaryNative` integer `signed_store` at `dst_ptr`, truncating from `store_w` to `byte_width * 8` if needed.
///
/// # Arguments
///
/// * `signed_store` - Signed SSA integer at `store_w`.
/// * `widths` - `(byte_width, store_w)` native byte width and storage SSA width.
/// * `dst_ptr` - Destination memory pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_store_binary_native_value<'ctx, 'b, 'e: 'b>(
    signed_store: Value<'ctx, 'b>,
    widths: (u8, FastNumericWidth),
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (byte_width, store_w) = widths;
    let raw = state.ctx.raw();
    let dst_bits = u32::from(byte_width) * 8;
    let out_v = if dst_bits == store_w.bit_width() {
        signed_store
    } else {
        let mem_ty: Type<'ctx> = IntegerType::new(raw, dst_bits).into();
        append_val(
            block,
            arith::trunci(signed_store, mem_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let _ignored = block.append_operation(llvm::store(
        raw,
        out_v,
        dst_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
}

/// Packs `(mag_store, pack_neg)` into a `PackedBcd` destination at `dst_ptr` (inline or outlined).
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg)` at `store_w`.
/// * `layout` - `(digits, sign_rule, store_w)` packed BCD layout and SSA width.
/// * `dst_ptr` - Destination memory pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_store_packed_bcd_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, PackedSignRule, FastNumericWidth),
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mag_store, pack_neg) = vals;
    let (digits, sign_rule, store_w) = layout;
    if state
        .decimal_policy
        .should_outline_codec_digits(digits.get())
    {
        let _ignored = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::PackPackedBcd { digits, sign_rule },
            &[mag_store, pack_neg, dst_ptr],
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        return;
    }
    let nibs = emit_extract_decimal_digits_i8(
        mag_store,
        store_w,
        digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_pack_nibbles_to_comp3(
        &Comp3PackSpec {
            nibbles_msb: &nibs,
            is_neg: pack_neg,
            sign_rule,
            dst_ptr,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Packs `(mag_store, pack_neg)` into a `ZonedDisplay` destination at `dst_ptr` (inline or outlined).
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg)` at `store_w`.
/// * `layout` - `(digits, sign, dialect)` zoned display layout.
/// * `dst_info` - `(dst_ptr, store_w)` destination pointer and storage SSA width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_store_zoned_display_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    dst_info: (Value<'ctx, 'b>, FastNumericWidth),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mag_store, pack_neg) = vals;
    let (digits, sign, dialect) = layout;
    let (dst_ptr, store_w) = dst_info;
    if state
        .decimal_policy
        .should_outline_codec_digits(digits.get())
    {
        let _ignored = emit_call_outlined_decimal_helper(
            OutlinedDecimalHelperKey::PackZonedDisplay {
                digits,
                sign,
                dialect,
            },
            &[mag_store, pack_neg, dst_ptr],
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        return;
    }
    let nibs = emit_extract_decimal_digits_i8(
        mag_store,
        store_w,
        digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_pack_nibbles_to_zoned_display(
        &ZonedDisplayPackSpec {
            nibbles_msb: &nibs,
            pack_neg,
            sign,
            dialect,
            dst_ptr,
        },
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Emits physical memory store of `(mag_store, pack_neg, signed_store)` into `dst_ptr` according to `dst_kind`.
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg, signed_store)` at `dst_kind.stored_width()`.
/// * `dst_kind` - Destination `FastDecimalStoreKind`.
/// * `dst_ptr` - Destination memory pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_store_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_kind: FastDecimalStoreKind,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mag_store, pack_neg, signed_store) = vals;
    let store_w = dst_kind.stored_width();
    match dst_kind {
        FastDecimalStoreKind::BinaryNative { byte_width, .. } => {
            emit_store_binary_native_value(
                signed_store,
                (byte_width, store_w),
                dst_ptr,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        FastDecimalStoreKind::PackedBcd {
            digits, sign_rule, ..
        } => {
            emit_store_packed_bcd_value(
                (mag_store, pack_neg),
                (digits, sign_rule, store_w),
                dst_ptr,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        FastDecimalStoreKind::UnsignedAsciiZoned { digits, .. } => {
            if state
                .decimal_policy
                .should_outline_codec_digits(digits.get())
            {
                let _ignored = emit_call_outlined_decimal_helper(
                    OutlinedDecimalHelperKey::PackUnsignedAsciiZoned { digits },
                    &[mag_store, dst_ptr],
                    &[],
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                return;
            }
            let nibs = emit_extract_decimal_digits_i8(
                mag_store,
                store_w,
                digits.get(),
                block,
                prog_ctx,
                state,
                loc,
            );
            emit_pack_nibbles_to_unsigned_zoned_ascii(&nibs, dst_ptr, block, prog_ctx, state, loc);
        }
        FastDecimalStoreKind::ZonedDisplay {
            digits,
            sign,
            dialect,
        } => {
            emit_store_zoned_display_value(
                (mag_store, pack_neg),
                (digits, sign, dialect),
                (dst_ptr, store_w),
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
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

/// Stores `(mag_store, pack_neg, signed_store)` into a hoisted loop `alloca` slot if `req.dst_place` is active in
/// `prog_ctx.hoisted_loop_decimals`, or packs directly into `req.dst_ptr` otherwise.
///
/// # Arguments
///
/// * `req` - Store triple and destination place/kind/pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_store_or_hoist_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    req: &FastDecimalStoreReq<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if req.dst_place.subscripts.is_empty()
        && let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&req.dst_place.item)
            .copied()
    {
        let raw = state.ctx.raw();
        let _ignored = block.append_operation(llvm::store(
            raw,
            req.signed_store,
            hoisted.val_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ignored = block.append_operation(llvm::store(
            raw,
            req.pack_neg,
            hoisted.neg_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let one = append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
            prog_ctx.fallback_val,
        );
        let _ignored = block.append_operation(llvm::store(
            raw,
            one,
            hoisted.dirty_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        return;
    }
    emit_store_fast_decimal_value(
        (req.mag_store, req.pack_neg, req.signed_store),
        req.dst_kind,
        req.dst_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Packs `(signed_val, pack_neg)` (`Bits64` or `Bits128`) back into `dst_ptr` on loop exit.
///
/// # Arguments
///
/// * `hoisted_vals` - `(signed_val, pack_neg)` loaded from hoisted loop `alloca`s.
/// * `dst_kind` - Destination [`FastDecimalStoreKind`].
/// * `dst_ptr` - Destination byte pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_pack_signed_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    hoisted_vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_kind: FastDecimalStoreKind,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (signed_val, pack_neg) = hoisted_vals;
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    let zero = emit_uint256_const(Uint256::ZERO, store_w, block, prog_ctx, state, loc);
    let alg_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, signed_val, zero, loc),
        prog_ctx.fallback_val,
    );
    let neg_mag = append_val(
        block,
        arith::subi(zero, signed_val, loc),
        prog_ctx.fallback_val,
    );
    let mag_store = append_val(
        block,
        arith::select(alg_neg, neg_mag, signed_val, loc),
        prog_ctx.fallback_val,
    );
    emit_store_fast_decimal_value(
        (mag_store, pack_neg, signed_val),
        dst_kind,
        dst_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Recursively collects non-aliased scalar `PackedBcd`, `UnsignedAsciiZoned`, and `ZonedDisplay` loads inside `expr`.
///
/// # Arguments
///
/// * `expr` - Verified [`FastDecimalExpr`] tree.
/// * `non_aliased` - Eligible standalone scalar [`DataItemId`] set.
/// * `loads` - Map populated with `(DataItemId -> (HirPlace, FastDecimalLoadKind, scale, max_digits))`.
pub(crate) fn collect_fast_decimal_expr_loads<'a>(
    expr: &FastDecimalExpr<'a>,
    non_aliased: &BTreeSet<DataItemId>,
    loads: &mut BTreeMap<DataItemId, (&'a HirPlace, FastDecimalLoadKind, i16, u8)>,
) {
    match expr {
        FastDecimalExpr::Const { .. } => {}
        FastDecimalExpr::Load {
            place,
            kind,
            scale,
            max_digits,
        } => {
            if place.subscripts.is_empty()
                && non_aliased.contains(&place.item)
                && matches!(
                    kind,
                    FastDecimalLoadKind::PackedBcd { .. }
                        | FastDecimalLoadKind::UnsignedAsciiZoned { .. }
                        | FastDecimalLoadKind::ZonedDisplay { .. }
                )
            {
                let _ignored =
                    loads
                        .entry(place.item)
                        .or_insert((*place, *kind, *scale, *max_digits));
            }
        }
        FastDecimalExpr::Neg { inner, .. } => {
            collect_fast_decimal_expr_loads(inner, non_aliased, loads);
        }
        FastDecimalExpr::AddSub { lhs, rhs, .. } | FastDecimalExpr::Mul { lhs, rhs, .. } => {
            collect_fast_decimal_expr_loads(lhs, non_aliased, loads);
            collect_fast_decimal_expr_loads(rhs, non_aliased, loads);
        }
        FastDecimalExpr::IntModRem {
            dividend, divisor, ..
        } => {
            collect_fast_decimal_expr_loads(dividend, non_aliased, loads);
            collect_fast_decimal_expr_loads(divisor, non_aliased, loads);
        }
    }
}

/// Collects non-aliased scalar `PackedBcd`, `UnsignedAsciiZoned`, and `ZonedDisplay` loads and stores in `plan`.
///
/// # Arguments
///
/// * `plan` - Verified [`FastDecimalArithPlan`].
/// * `non_aliased` - Eligible standalone scalar [`DataItemId`] set.
/// * `loads` - Map populated with scalar decimal loads.
/// * `stores` - Map populated with `(DataItemId -> (HirPlace, FastDecimalStoreKind, scale))`.
pub(crate) fn collect_fast_decimal_plan_accesses<'a>(
    plan: &FastDecimalArithPlan<'a>,
    non_aliased: &BTreeSet<DataItemId>,
    loads: &mut BTreeMap<DataItemId, (&'a HirPlace, FastDecimalLoadKind, i16, u8)>,
    stores: &mut BTreeMap<DataItemId, (&'a HirPlace, FastDecimalStoreKind, i16)>,
) {
    match &plan.rhs {
        FastDecimalRhs::Expr { expr: e, .. } => {
            collect_fast_decimal_expr_loads(e, non_aliased, loads);
        }
        FastDecimalRhs::TopDiv {
            dividend, divisor, ..
        } => {
            collect_fast_decimal_expr_loads(dividend, non_aliased, loads);
            collect_fast_decimal_expr_loads(divisor, non_aliased, loads);
        }
    }
    if plan.dst_place.subscripts.is_empty()
        && non_aliased.contains(&plan.dst_place.item)
        && matches!(
            plan.dst_kind,
            FastDecimalStoreKind::PackedBcd { .. }
                | FastDecimalStoreKind::UnsignedAsciiZoned { .. }
                | FastDecimalStoreKind::ZonedDisplay { .. }
        )
    {
        let _ignored = stores.entry(plan.dst_place.item).or_insert((
            plan.dst_place,
            plan.dst_kind,
            plan.dst_scale,
        ));
    }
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

/// Emits a guarded `scf.if` diamond yielding the live signed SSA value into `bb_cache` for a cacheable scalar destination.
///
/// # Arguments
///
/// * `gctx` - Pre-evaluated store payload and exception predicates.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_cached_guarded_decimal_arith<'ctx, 'b, 'e: 'b>(
    gctx: &GuardedDecimalStoreCtx<'_, '_, '_, 'ctx, 'b>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let plan = gctx.spec.plan;
    let store_w = plan.dst_kind.stored_width();
    let store_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), store_w.bit_width()).into();
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    if gctx.has_se {
        keep_unit(
            crate::lower_m13::emit_note_ec_size_error(
                (gctx.div_zero, gctx.proh_err),
                gctx.spec.span,
                &then_blk,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }
    lower_stmt_slice_ok(gctx.spec.se_handlers.0, &then_blk, prog_ctx, state);
    let (lk, md) = plan.dst_kind.to_load_kind_and_digits();
    let load_e = FastDecimalExpr::Load {
        place: plan.dst_place,
        kind: lk,
        scale: plan.dst_scale,
        max_digits: md,
    };
    let untouched_v = eval_fast_decimal_expr_ok(
        &load_e,
        store_w,
        &FastDecimalBlockCache::new(),
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[untouched_v], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    emit_store_or_hoist_fast_decimal_value(&gctx.store_req, &else_blk, prog_ctx, state, loc);
    let _ignored = else_blk.append_operation(scf::r#yield(&[gctx.store_req.signed_store], loc));
    let live_val = append_val(
        block,
        scf::r#if(gctx.guard_cond, &[store_ty], then_reg, else_reg, loc),
        prog_ctx.fallback_val,
    );
    bb_cache.insert(
        plan.dst_place.item,
        CachedFastDecimal {
            signed_val: live_val,
            width: store_w,
            scale: plan.dst_scale,
        },
    );
}

/// Emits a void guarded `scf.if` diamond for an aliased, subscripted, or `NOT ON SIZE ERROR` destination.
///
/// # Arguments
///
/// * `gctx` - Pre-evaluated store payload and exception predicates.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_uncached_guarded_decimal_arith<'ctx, 'b, 'e: 'b>(
    gctx: &GuardedDecimalStoreCtx<'_, '_, '_, 'ctx, 'b>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    if gctx.has_se {
        keep_unit(
            crate::lower_m13::emit_note_ec_size_error(
                (gctx.div_zero, gctx.proh_err),
                gctx.spec.span,
                &then_blk,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }
    lower_stmt_slice_ok(gctx.spec.se_handlers.0, &then_blk, prog_ctx, state);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    emit_store_or_hoist_fast_decimal_value(&gctx.store_req, &else_blk, prog_ctx, state, loc);
    lower_stmt_slice_ok(gctx.spec.se_handlers.1, &else_blk, prog_ctx, state);
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(gctx.guard_cond, &[], then_reg, else_reg, loc));
    bb_cache.remove(gctx.spec.plan.dst_place.item);
}

/// Dispatches guarded (`SIZE ERROR` or `TopDiv`) decimal emission via cached or uncached `scf.if`.
///
/// # Arguments
///
/// * `gctx` - Pre-evaluated store payload and exception predicates.
/// * `can_cache_dst` - Whether the destination scalar is eligible for `bb_cache` insertion.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn dispatch_guarded_decimal_arith<'ctx, 'b, 'e: 'b>(
    gctx: &GuardedDecimalStoreCtx<'_, '_, '_, 'ctx, 'b>,
    can_cache_dst: bool,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if gctx.has_se {
        bb_cache.clear();
    }
    if can_cache_dst {
        emit_cached_guarded_decimal_arith(gctx, bb_cache, block, prog_ctx, state, loc);
    } else {
        emit_uncached_guarded_decimal_arith(gctx, bb_cache, block, prog_ctx, state, loc);
    }
}

/// Updates `bb_cache` for `plan.dst_place.item` after an unguarded decimal store.
///
/// # Arguments
///
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `plan` - Active `FastDecimalArithPlan`.
/// * `signed_store` - Stored signed SSA value.
/// * `can_cache_dst` - Whether `plan.dst_place` is eligible for caching.
fn update_bb_cache_after_unguarded_store<'ctx, 'b>(
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    plan: &FastDecimalArithPlan<'_>,
    signed_store: Value<'ctx, 'b>,
    can_cache_dst: bool,
) {
    if can_cache_dst {
        bb_cache.insert(
            plan.dst_place.item,
            CachedFastDecimal {
                signed_val: signed_store,
                width: plan.dst_kind.stored_width(),
                scale: plan.dst_scale,
            },
        );
    } else {
        bb_cache.remove(plan.dst_place.item);
    }
}

/// Emits inline MLIR for a `FastDecimalArithPlan` (including `ROUNDED`, `ON SIZE ERROR`, and basic-block SSA register caching).
///
/// # Arguments
///
/// * `spec` - Arithmetic plan, `SIZE ERROR` handler slices, source span, and non-aliased set.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if operand, destination, or `SIZE ERROR` handler lowering fails.
pub(crate) fn emit_fast_decimal_arith<'ctx, 'b, 'e: 'b>(
    spec: &FastDecimalArithEmitSpec<'_, '_>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let plan = spec.plan;
    let (on_se, not_se) = spec.se_handlers;
    let has_se = !on_se.is_empty() || !not_se.is_empty();
    let is_top_div = matches!(plan.rhs, FastDecimalRhs::TopDiv { .. });
    let loc = state.loc_or_unknown(spec.span);

    let fb = prog_ctx.fallback_val;
    let fallback_rhs = EvaluatedPlanRhs {
        rounded_mag: fb,
        true_neg: fb,
        div_zero: fb,
        proh_err: fb,
        eval_w: FastNumericWidth::Bits64,
    };
    let rhs_out = keep_ok(
        eval_and_round_plan_rhs(plan, bb_cache, block, prog_ctx, state, loc),
        fallback_rhs,
        state,
    );
    let pre_wrap = PreWrapRoundedVal {
        rounded_mag: rhs_out.rounded_mag,
        true_neg: rhs_out.true_neg,
        eval_w: rhs_out.eval_w,
    };
    let (mag_store, alg_neg, cap_ov, signed_store) =
        check_and_wrap_store_value(&pre_wrap, plan.dst_kind, block, prog_ctx, state, loc);
    let dst_view = lower_place_view_ok(plan.dst_place, block, prog_ctx, state);
    let pack_req = StorePackNegReq {
        plan,
        pre_wrap,
        alg_neg,
        dst_ptr: dst_view.ptr,
    };
    let final_neg = emit_resolve_store_pack_neg(&pack_req, block, prog_ctx, state, loc);
    let can_cache_dst = plan.dst_place.subscripts.is_empty()
        && spec.non_aliased.contains(&plan.dst_place.item)
        && not_se.is_empty();
    let store_req = FastDecimalStoreReq {
        mag_store,
        pack_neg: final_neg,
        signed_store,
        dst_place: plan.dst_place,
        dst_kind: plan.dst_kind,
        dst_ptr: dst_view.ptr,
    };

    if has_se || is_top_div {
        let guard_cond = if has_se {
            let err1 = append_val(
                block,
                arith::ori(rhs_out.div_zero, rhs_out.proh_err, loc),
                fb,
            );
            append_val(block, arith::ori(err1, cap_ov, loc), fb)
        } else {
            rhs_out.div_zero
        };
        let gctx = GuardedDecimalStoreCtx {
            spec,
            store_req,
            guard_cond,
            div_zero: rhs_out.div_zero,
            proh_err: rhs_out.proh_err,
            has_se,
        };
        dispatch_guarded_decimal_arith(&gctx, can_cache_dst, bb_cache, block, prog_ctx, state, loc);
        return Ok(());
    }

    emit_store_or_hoist_fast_decimal_value(&store_req, block, prog_ctx, state, loc);
    update_bb_cache_after_unguarded_store(bb_cache, plan, signed_store, can_cache_dst);
    finish_ok((), state)
}

/// Emits an inline `i1` relational comparison for [`FastDecimalCmpPlan`].
///
/// # Arguments
///
/// * `op` - Relational operator (`Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge`).
/// * `plan` - Classified [`FastDecimalCmpPlan`].
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand evaluation fails.
pub(crate) fn emit_fast_decimal_cmp<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    plan: &FastDecimalCmpPlan<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let w = plan.eval_width;
    let mut lv = eval_fast_decimal_expr_ok(&plan.lhs, w, bb_cache, block, prog_ctx, state, loc);
    let mut rv = eval_fast_decimal_expr_ok(&plan.rhs, w, bb_cache, block, prog_ctx, state, loc);
    if plan.align.lhs_scale_up > 0 {
        let f = emit_pow10_const(plan.align.lhs_scale_up, w, block, prog_ctx, state, loc);
        lv = append_val(block, arith::muli(lv, f, loc), prog_ctx.fallback_val);
    }
    if plan.align.rhs_scale_up > 0 {
        let f = emit_pow10_const(plan.align.rhs_scale_up, w, block, prog_ctx, state, loc);
        rv = append_val(block, arith::muli(rv, f, loc), prog_ctx.fallback_val);
    }
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Slt,
        HirRelOp::Le => CmpiPredicate::Sle,
        HirRelOp::Gt => CmpiPredicate::Sgt,
        HirRelOp::Ge => CmpiPredicate::Sge,
    };
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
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

impl OutlinedDecimalHelperKey {
    /// Returns a deterministic, collision-free private symbol name for `self`.
    #[must_use]
    fn symbol_name(self) -> String {
        match self {
            Self::UnpackPackedBcd {
                byte_len,
                digits,
                sign_rule,
            } => format!(
                "__cobol_dec_unpack_bcd_{}b_{}d_{}",
                byte_len.get(),
                digits.get(),
                packed_sign_tag(sign_rule),
            ),
            Self::PackPackedBcd { digits, sign_rule } => format!(
                "__cobol_dec_pack_bcd_{}d_{}",
                digits.get(),
                packed_sign_tag(sign_rule),
            ),
            Self::UnpackUnsignedAsciiZoned { byte_len } => {
                format!("__cobol_dec_unpack_uzoned_{byte_len}d")
            }
            Self::PackUnsignedAsciiZoned { digits } => {
                format!("__cobol_dec_pack_uzoned_{}d", digits.get())
            }
            Self::UnpackZonedDisplay {
                digits,
                sign,
                dialect,
            } => format!(
                "__cobol_dec_unpack_zoned_{}d_{}_{}",
                digits.get(),
                numeric_sign_tag(sign),
                overpunch_dialect_tag(dialect),
            ),
            Self::PackZonedDisplay {
                digits,
                sign,
                dialect,
            } => format!(
                "__cobol_dec_pack_zoned_{}d_{}_{}",
                digits.get(),
                numeric_sign_tag(sign),
                overpunch_dialect_tag(dialect),
            ),
            Self::UdivRemPow10Rounded {
                width,
                exp,
                rounding,
            } => format!(
                "__cobol_dec_udiv_pow10_i{}_e{exp}_{}",
                width.bit_width(),
                rounding_tag(rounding),
            ),
            Self::UremPow10U128 { exp } => format!("__cobol_dec_urem_pow10_i128_e{exp}"),
            Self::TopDivRemRounded { width, rounding } => format!(
                "__cobol_dec_topdiv_i{}_{}",
                width.bit_width(),
                rounding_tag(rounding),
            ),
        }
    }
}

/// Returns a short symbol suffix for [`PackedSignRule`].
///
/// # Arguments
///
/// * `rule` - BCD sign nibble convention.
const fn packed_sign_tag(rule: PackedSignRule) -> &'static str {
    match rule {
        PackedSignRule::SignedStandard => "s",
        PackedSignRule::UnsignedStandardF => "uf",
        PackedSignRule::UnsignedComp6NoSignNibble => "c6",
    }
}

/// Returns a short symbol suffix for [`NumericSignSpec`].
///
/// # Arguments
///
/// * `sign` - Zoned sign placement and mode.
const fn numeric_sign_tag(sign: NumericSignSpec) -> &'static str {
    match sign {
        NumericSignSpec::Unsigned => "u",
        NumericSignSpec::EmbeddedLeading => "el",
        NumericSignSpec::EmbeddedTrailing => "et",
        NumericSignSpec::SeparateLeading => "sl",
        NumericSignSpec::SeparateTrailing => "st",
    }
}

/// Returns a short symbol suffix for [`OverpunchDialect`].
///
/// # Arguments
///
/// * `dialect` - Overpunch byte dialect.
const fn overpunch_dialect_tag(dialect: OverpunchDialect) -> &'static str {
    match dialect {
        OverpunchDialect::AsciiGnu => "gnu",
        OverpunchDialect::Cobol85Standard => "c85",
        OverpunchDialect::MicroFocus => "mf",
        OverpunchDialect::EbcdicIbm => "ebc",
    }
}

/// Returns a short symbol suffix for [`HirRounding`].
///
/// # Arguments
///
/// * `rounding` - ISO rounding mode.
const fn rounding_tag(rounding: HirRounding) -> &'static str {
    match rounding {
        HirRounding::Truncate => "trunc",
        HirRounding::NearestAwayFromZero => "nafz",
        HirRounding::NearestEven => "neven",
        HirRounding::NearestTowardZero => "ntz",
        HirRounding::AwayFromZero => "afz",
        HirRounding::TowardGreater => "tgr",
        HirRounding::TowardLesser => "tls",
        HirRounding::Prohibited => "proh",
    }
}

/// Synthesizes (once per module) and invokes a module-private `@__cobol_dec_*` helper function.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `args` - Caller SSA arguments.
/// * `res_tys` - Result SSA types of the helper function.
/// * `block` - Caller insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Mutable module lowering state owning `outlined_decimal_helpers`.
/// * `loc` - Caller source location.
fn emit_call_outlined_decimal_helper<'ctx, 'b, 'e: 'b>(
    key: OutlinedDecimalHelperKey,
    args: &[Value<'ctx, 'b>],
    res_tys: &[Type<'ctx>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let sym = key.symbol_name();
    if state.outlined_decimal_helpers.insert(sym.clone()) {
        let arg_tys: Vec<Type<'ctx>> = args.iter().map(ValueLike::r#type).collect();
        synthesize_outlined_decimal_helper_func(key, &sym, &arg_tys, res_tys, prog_ctx, state);
    }
    let raw = state.ctx.raw();
    let call_op = crate::ops::unwrap_built_op(
        OperationBuilder::new("cobol_dec.call", loc)
            .add_attributes(&[(
                Identifier::new(raw, "callee"),
                StringAttribute::new(raw, &sym).into(),
            )])
            .add_operands(args)
            .add_results(res_tys)
            .build(),
        loc,
    );
    let appended = block.append_operation(call_op);
    (0..res_tys.len())
        .map(|idx| {
            appended
                .result(idx)
                .map_or(prog_ctx.fallback_val, Value::from)
        })
        .collect()
}

/// Synthesizes a `func.func private @<sym>` definition for `key` and appends it to `state.module`.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `sym` - Mangled private function symbol name.
/// * `arg_tys` - Helper parameter types.
/// * `res_tys` - Helper return types.
/// * `prog_ctx` - Enclosing program lowering context supplying formatting/target metadata.
/// * `state` - Module lowering state receiving the `func.func` operation.
fn synthesize_outlined_decimal_helper_func<'ctx>(
    key: OutlinedDecimalHelperKey,
    sym: &str,
    arg_tys: &[Type<'ctx>],
    res_tys: &[Type<'ctx>],
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &ModuleLowerState<'_, 'ctx>,
) {
    let raw = state.ctx.raw();
    let uloc = state.ctx.unknown_location();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let arg_sig: Vec<(Type<'ctx>, Location<'ctx>)> = arg_tys.iter().map(|&t| (t, uloc)).collect();
    let region = Region::new();
    {
        let entry_blk = region.append_block(Block::new(&arg_sig));
        let seed_op = arith::constant(raw, IntegerAttribute::new(i32_ty, 0).into(), uloc);
        let appended_seed = entry_blk.append_operation(seed_op);
        for seed_val in (0..1).filter_map(|i| appended_seed.result(i).ok().map(Value::from)) {
            let helper_ctx = prog_ctx.for_outlined_helper(&entry_blk, appended_seed, seed_val);
            let a0 = entry_blk.argument(0).map_or(seed_val, Value::from);
            let a1 = entry_blk.argument(1).map_or(seed_val, Value::from);
            let a2 = entry_blk.argument(2).map_or(seed_val, Value::from);
            let ret_vals = emit_outlined_decimal_helper_body(
                key,
                (a0, a1, a2),
                &entry_blk,
                &helper_ctx,
                state,
                uloc,
            );
            let _ignored = entry_blk.append_operation(func::r#return(&ret_vals, uloc));
        }
    }
    let fn_ty = FunctionType::new(raw, arg_tys, res_tys);
    let fallback_attr: Attribute<'ctx> = StringAttribute::new(raw, "noinline").into();
    let passthrough_arr = Attribute::parse(raw, "[\"noinline\"]").unwrap_or(fallback_attr);
    let passthrough_key = melior::active_llvm_toolchain_version().func_passthrough_attr_key();
    let fn_attrs = [
        (
            Identifier::new(raw, "sym_visibility"),
            StringAttribute::new(raw, "private").into(),
        ),
        (Identifier::new(raw, passthrough_key), passthrough_arr),
    ];
    let fn_op = func::func(
        raw,
        StringAttribute::new(raw, sym),
        TypeAttribute::new(fn_ty.into()),
        region,
        &fn_attrs,
        uloc,
    );
    let _ignored = state.module.body().append_operation(fn_op);
}

/// Selects `Bits64` (`<= 18` digits) or `Bits128` (`> 18` digits) for outlined codec helpers.
///
/// # Arguments
///
/// * `digits` - Declared storage `PICTURE` digit count.
const fn codec_helper_width(digits: u8) -> FastNumericWidth {
    if digits <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    }
}

/// Emits the body of an outlined `PackPackedBcd` helper.
///
/// # Arguments
///
/// * `args` - `(mag_val, is_neg, dst_ptr)` entry-block parameter SSA values.
/// * `layout` - `(digits, sign_rule)` BCD layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_pack_bcd_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, PackedSignRule),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let (digits, sign_rule) = layout;
    let w = codec_helper_width(digits.get());
    let nibs = emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
    emit_pack_nibbles_to_comp3(
        &Comp3PackSpec {
            nibbles_msb: &nibs,
            is_neg: a1,
            sign_rule,
            dst_ptr: a2,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    Vec::new()
}

/// Emits the body of an outlined `PackZonedDisplay` helper.
///
/// # Arguments
///
/// * `args` - `(mag_val, pack_neg, dst_ptr)` entry-block parameter SSA values.
/// * `layout` - `(digits, sign, dialect)` zoned display layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_pack_zoned_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let (digits, sign, dialect) = layout;
    let w = codec_helper_width(digits.get());
    let nibs = emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
    emit_pack_nibbles_to_zoned_display(
        &ZonedDisplayPackSpec {
            nibbles_msb: &nibs,
            pack_neg: a1,
            sign,
            dialect,
            dst_ptr: a2,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    Vec::new()
}

/// Emits the body of an outlined `UdivRemPow10Rounded` helper.
///
/// # Arguments
///
/// * `args` - `(num_mag, true_neg)` entry-block parameter SSA values.
/// * `meta` - `(width, exp, rounding)` evaluation width, power-of-10 exponent, and ISO rounding mode.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_udiv_rem_pow10_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    meta: (FastNumericWidth, u8, HirRounding),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1) = args;
    let (width, exp, rounding) = meta;
    let den = emit_pow10_const(exp, width, block, helper_ctx, state, loc);
    let (q_mag, r_mag) = if width == FastNumericWidth::Bits128 {
        emit_udiv_rem_u128_by_pow10(a0, exp, block, helper_ctx, state, loc)
    } else {
        emit_unsigned_div_rem_inline(a0, den, width, block, helper_ctx, state, loc)
    };
    let (rounded, proh) = emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den: den,
            true_neg: a1,
            rounding,
            width,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    vec![rounded, proh]
}

/// Emits the body of an outlined `TopDivRemRounded` helper.
///
/// # Arguments
///
/// * `args` - `(num_mag, safe_den, true_neg)` entry-block parameter SSA values.
/// * `meta` - `(width, rounding)` evaluation width and ISO rounding mode.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_top_div_rem_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    meta: (FastNumericWidth, HirRounding),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let (width, rounding) = meta;
    let (q_mag, r_mag) = emit_unsigned_div_rem_inline(a0, a1, width, block, helper_ctx, state, loc);
    let (rounded, proh) = emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den: a1,
            true_neg: a2,
            rounding,
            width,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    vec![rounded, proh]
}

/// Emits the body of an outlined `UnpackPackedBcd` helper.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `layout` - `(byte_len, digits, sign_rule)` BCD layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_unpack_bcd_body<'ctx, 'b>(
    ptr: Value<'ctx, 'b>,
    layout: (PackedByteLen, DigitCount, PackedSignRule),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (byte_len, digits, sign_rule) = layout;
    let spec = PackedBcdUnpackSpec {
        ptr,
        byte_len,
        digits,
        sign_rule,
    };
    vec![emit_unpack_comp3_to_int_inline(&spec, block, helper_ctx, state, loc).0]
}

/// Emits the body of an outlined `UnpackZonedDisplay` helper.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `layout` - `(digits, sign, dialect)` zoned display layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_unpack_zoned_body<'ctx, 'b>(
    ptr: Value<'ctx, 'b>,
    layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (digits, sign, dialect) = layout;
    let spec = ZonedDisplayUnpackSpec {
        ptr,
        digits,
        sign,
        dialect,
    };
    let (v, neg, _) = emit_unpack_zoned_display_inline(&spec, block, helper_ctx, state, loc);
    vec![v, neg]
}

/// Emits the body of an outlined `PackUnsignedAsciiZoned` helper.
///
/// # Arguments
///
/// * `args` - `(mag_val, dst_ptr)` entry-block parameter SSA values.
/// * `digits` - Declared decimal digit count.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_pack_uzoned_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    digits: DigitCount,
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1) = args;
    let w = codec_helper_width(digits.get());
    let nibs = emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
    emit_pack_nibbles_to_unsigned_zoned_ascii(&nibs, a1, block, helper_ctx, state, loc);
    Vec::new()
}

/// Emits the body operations of a synthesized `@__cobol_dec_*` helper and returns its `func.return` operands.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `args` - `(arg0, arg1, arg2)` entry-block parameter SSA values.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
fn emit_outlined_decimal_helper_body<'ctx, 'b>(
    key: OutlinedDecimalHelperKey,
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    use OutlinedDecimalHelperKey as K;
    let (a0, a1, a2) = args;
    match key {
        K::UnpackPackedBcd {
            byte_len,
            digits,
            sign_rule,
        } => emit_outlined_unpack_bcd_body(
            a0,
            (byte_len, digits, sign_rule),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::PackPackedBcd { digits, sign_rule } => emit_outlined_pack_bcd_body(
            (a0, a1, a2),
            (digits, sign_rule),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::UnpackUnsignedAsciiZoned { byte_len } => {
            vec![
                emit_unpack_unsigned_zoned_ascii_inline(
                    a0, byte_len, block, helper_ctx, state, loc,
                )
                .0,
            ]
        }
        K::PackUnsignedAsciiZoned { digits } => {
            emit_outlined_pack_uzoned_body((a0, a1), digits, block, helper_ctx, state, loc)
        }
        K::UnpackZonedDisplay {
            digits,
            sign,
            dialect,
        } => emit_outlined_unpack_zoned_body(
            a0,
            (digits, sign, dialect),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::PackZonedDisplay {
            digits,
            sign,
            dialect,
        } => emit_outlined_pack_zoned_body(
            (a0, a1, a2),
            (digits, sign, dialect),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::UdivRemPow10Rounded {
            width,
            exp,
            rounding,
        } => emit_outlined_udiv_rem_pow10_body(
            (a0, a1),
            (width, exp, rounding),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::UremPow10U128 { exp } => {
            vec![emit_udiv_rem_u128_by_pow10(a0, exp, block, helper_ctx, state, loc).1]
        }
        K::TopDivRemRounded { width, rounding } => emit_outlined_top_div_rem_body(
            (a0, a1, a2),
            (width, rounding),
            block,
            helper_ctx,
            state,
            loc,
        ),
    }
}

/// Returns `true` when `tpl` (`1..=18` digits, `RetainZero`, `HasHardDigit`) can be formatted inline
/// via branchless 64-bit integer division and `simd128` vector byte stores without any runtime FFI call.
///
/// # Arguments
///
/// * `tpl` - Compiled [`FastNumericEditTemplate`].
#[must_use]
pub(crate) fn is_inline_simd_scatter_eligible(tpl: &FastNumericEditTemplate) -> bool {
    if tpl.digits.get() > 18
        || tpl.blank_zero != BlankZeroSpec::RetainZero
        || tpl.hard_digit != HardDigitPresence::HasHardDigit
    {
        return false;
    }
    if tpl.float_sym == FastFloatSymbol::None {
        return !tpl
            .slots
            .iter()
            .any(|s| matches!(s, FastEditSlotOp::FloatAnchor | FastEditSlotOp::FloatDigit));
    }
    // Verify floating positions form a single contiguous prefix exited by a significance-forcing slot.
    let mut phase = 0_u8;
    for &slot in &tpl.slots {
        match phase {
            0 => match slot {
                FastEditSlotOp::FloatAnchor => phase = 1,
                FastEditSlotOp::FixedSignPlus
                | FastEditSlotOp::FixedSignMinus
                | FastEditSlotOp::FixedCurrencyByte(_) => {}
                _ => return false,
            },
            1 => match slot {
                FastEditSlotOp::FloatDigit
                | FastEditSlotOp::GroupSep
                | FastEditSlotOp::InsertBlank
                | FastEditSlotOp::InsertZero
                | FastEditSlotOp::InsertSlash => {}
                FastEditSlotOp::DigitSlot
                | FastEditSlotOp::DecimalPoint
                | FastEditSlotOp::ImpliedDecimal => phase = 2,
                _ => return false,
            },
            _ => {
                if matches!(
                    slot,
                    FastEditSlotOp::FloatAnchor
                        | FastEditSlotOp::FloatDigit
                        | FastEditSlotOp::ZeroSuppress
                ) {
                    return false;
                }
            }
        }
    }
    phase == 2
}

/// Rescales `mag64` (`|src_val|`) by `scale_diff` (`dst_scale - src_scale`) and wraps modulo `10^digits` in `i64`.
///
/// # Arguments
///
/// * `mag64` - Unsigned `i64` source magnitude (`0 <= mag64 < 10^18`).
/// * `scale_diff` - `i32::from(dst_scale) - i32::from(src_scale)`.
/// * `digits` - Destination `PICTURE` digit count (`1..=18`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_rescale_and_fit_i64<'ctx, 'b, 'e: 'b>(
    mag64: Value<'ctx, 'b>,
    scale_diff: i32,
    digits: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let pow10_i64 = |exp: u8| -> Value<'ctx, 'b> {
        let p = 10_u64.checked_pow(u32::from(exp)).unwrap_or(1);
        emit_i64(i64::try_from(p).unwrap_or(1), block, prog_ctx, state, loc)
    };
    let cap64 = pow10_i64(digits);
    match scale_diff.cmp(&0) {
        core::cmp::Ordering::Equal => append_val(
            block,
            arith::remui(mag64, cap64, loc),
            prog_ctx.fallback_val,
        ),
        core::cmp::Ordering::Greater => {
            let up = u32::try_from(scale_diff).unwrap_or(0);
            if up >= u32::from(digits) {
                emit_i64(0, block, prog_ctx, state, loc)
            } else {
                let up_u8 = u8::try_from(up).unwrap_or(0);
                let rem_cap = pow10_i64(digits - up_u8);
                let mul = pow10_i64(up_u8);
                let rem = append_val(
                    block,
                    arith::remui(mag64, rem_cap, loc),
                    prog_ctx.fallback_val,
                );
                append_val(block, arith::muli(rem, mul, loc), prog_ctx.fallback_val)
            }
        }
        core::cmp::Ordering::Less => {
            let drop = u32::try_from(-scale_diff).unwrap_or(20);
            if drop > 18 {
                emit_i64(0, block, prog_ctx, state, loc)
            } else {
                let div64 = pow10_i64(u8::try_from(drop).unwrap_or(0));
                let q = append_val(
                    block,
                    arith::divui(mag64, div64, loc),
                    prog_ctx.fallback_val,
                );
                append_val(block, arith::remui(q, cap64, loc), prog_ctx.fallback_val)
            }
        }
    }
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

/// Emits an `i8` `arith.constant` SSA value for `byte_val`.
///
/// # Arguments
///
/// * `byte_val` - Unsigned byte literal.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_i8_const<'ctx, 'b, 'e: 'b>(
    byte_val: u8,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    append_val(
        block,
        arith::constant(
            raw,
            IntegerAttribute::new(i8_ty, i64::from(byte_val)).into(),
            loc,
        ),
        prog_ctx.fallback_val,
    )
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

/// Rescales `req.src_val`, extracts decimal `i8` nibbles, and pre-builds shared `i1`/`i8` constants.
///
/// # Arguments
///
/// * `req` - Unpacked `i64` source, scale delta, template, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn prepare_numeric_edit_ssa_env<'a, 'ctx, 'b, 'e: 'b>(
    req: &FastNumericEditedMoveReq<'a, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> NumericEditSsaEnv<'a, 'ctx, 'b> {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let true_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 1).into(), loc),
        prog_ctx.fallback_val,
    );
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let raw_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, req.src_val, z64, loc),
        prog_ctx.fallback_val,
    );
    let neg_src = append_val(
        block,
        arith::subi(z64, req.src_val, loc),
        prog_ctx.fallback_val,
    );
    let mag64 = append_val(
        block,
        arith::select(raw_neg, neg_src, req.src_val, loc),
        prog_ctx.fallback_val,
    );
    let fitted_mag = emit_rescale_and_fit_i64(
        mag64,
        req.scale_diff,
        req.tpl.digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_neg = if req.tpl.sign_capability == Signedness::Signed {
        let nz = append_val(
            block,
            arith::cmpi(raw, CmpiPredicate::Ne, fitted_mag, z64, loc),
            prog_ctx.fallback_val,
        );
        append_val(block, arith::andi(raw_neg, nz, loc), prog_ctx.fallback_val)
    } else {
        false_i1
    };
    let nibs = emit_extract_decimal_digits_i8(
        fitted_mag,
        FastNumericWidth::Bits64,
        req.tpl.digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let space_c = emit_edit_i8_const(b' ', block, prog_ctx, state, loc);
    let fill_c = match req.tpl.suppress_fill {
        SuppressFillKind::Space => space_c,
        SuppressFillKind::Asterisk => emit_edit_i8_const(b'*', block, prog_ctx, state, loc),
    };
    NumericEditSsaEnv {
        tpl: req.tpl,
        nibs,
        is_neg,
        false_i1,
        true_i1,
        z8: emit_edit_i8_const(0, block, prog_ctx, state, loc),
        asc0: emit_edit_i8_const(b'0', block, prog_ctx, state, loc),
        space_c,
        plus_c: emit_edit_i8_const(b'+', block, prog_ctx, state, loc),
        minus_c: emit_edit_i8_const(b'-', block, prog_ctx, state, loc),
        fill_c,
    }
}

/// Emits one `FastEditSlotOp::ZeroSuppress` slot (`Z` or `*`) into `scan`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_zero_suppress_slot<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    scan.seen_sup_or_float = true;
    let nib = env.nibs.get(scan.dig_idx).copied().unwrap_or(env.z8);
    scan.dig_idx += 1;
    let d_nz = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, nib, env.z8, loc),
        prog_ctx.fallback_val,
    );
    scan.started = append_val(
        block,
        arith::ori(scan.started, d_nz, loc),
        prog_ctx.fallback_val,
    );
    let d_asc = append_val(
        block,
        arith::addi(nib, env.asc0, loc),
        prog_ctx.fallback_val,
    );
    scan.out_bytes.push(append_val(
        block,
        arith::select(scan.started, d_asc, env.fill_c, loc),
        prog_ctx.fallback_val,
    ));
}

/// Emits one `FastEditSlotOp::FloatDigit` slot (`+`, `-`, or currency floating position) into `scan`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_float_digit_slot<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    scan.seen_sup_or_float = true;
    let nib = env.nibs.get(scan.dig_idx).copied().unwrap_or(env.z8);
    scan.dig_idx += 1;
    let d_nz = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, nib, env.z8, loc),
        prog_ctx.fallback_val,
    );
    scan.started = append_val(
        block,
        arith::ori(scan.started, d_nz, loc),
        prog_ctx.fallback_val,
    );
    let d_asc = append_val(
        block,
        arith::addi(nib, env.asc0, loc),
        prog_ctx.fallback_val,
    );
    scan.float_positions
        .push((scan.out_bytes.len(), scan.started));
    scan.out_bytes.push(append_val(
        block,
        arith::select(scan.started, d_asc, env.space_c, loc),
        prog_ctx.fallback_val,
    ));
}

/// Emits one simple insertion character (`GroupSep`, `B`, `0`, or `/`) into `scan`.
///
/// # Arguments
///
/// * `lit_b` - ASCII insertion character byte.
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_insertion_slot<'ctx, 'b, 'e: 'b>(
    lit_b: u8,
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let lit_c = emit_edit_i8_const(lit_b, block, prog_ctx, state, loc);
    if scan.seen_sup_or_float {
        if scan.in_float_prefix {
            scan.float_positions
                .push((scan.out_bytes.len(), scan.started));
        }
        scan.out_bytes.push(append_val(
            block,
            arith::select(scan.started, lit_c, env.fill_c, loc),
            prog_ctx.fallback_val,
        ));
    } else {
        scan.out_bytes.push(lit_c);
    }
}

/// Emits a 2-byte trailing `CR` or `DB` sign indicator into `scan`.
///
/// # Arguments
///
/// * `pair` - `(first_byte, second_byte)` (`(b'C', b'R')` or `(b'D', b'B')`).
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_cr_db_slot<'ctx, 'b, 'e: 'b>(
    pair: (u8, u8),
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let c0 = emit_edit_i8_const(pair.0, block, prog_ctx, state, loc);
    let c1 = emit_edit_i8_const(pair.1, block, prog_ctx, state, loc);
    scan.out_bytes.push(append_val(
        block,
        arith::select(env.is_neg, c0, env.space_c, loc),
        prog_ctx.fallback_val,
    ));
    scan.out_bytes.push(append_val(
        block,
        arith::select(env.is_neg, c1, env.space_c, loc),
        prog_ctx.fallback_val,
    ));
}

/// Emits one `FastEditSlotOp::DigitSlot` (`9`) into `scan`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `loc` - Source location.
fn emit_edit_hard_digit_slot<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    loc: Location<'ctx>,
) {
    scan.in_float_prefix = false;
    let nib = env.nibs.get(scan.dig_idx).copied().unwrap_or(env.z8);
    scan.dig_idx += 1;
    scan.started = env.true_i1;
    scan.out_bytes.push(append_val(
        block,
        arith::addi(nib, env.asc0, loc),
        prog_ctx.fallback_val,
    ));
}

/// Appends the output byte(s) and significance transitions for one `FastEditSlotOp` into `scan`.
///
/// # Arguments
///
/// * `slot` - Current `FastEditSlotOp` instruction.
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and significance accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_single_slot<'ctx, 'b, 'e: 'b>(
    slot: FastEditSlotOp,
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    match slot {
        FastEditSlotOp::ImpliedDecimal => {
            scan.in_float_prefix = false;
            scan.started = env.true_i1;
        }
        FastEditSlotOp::DigitSlot => {
            emit_edit_hard_digit_slot(env, scan, block, prog_ctx, loc);
        }
        FastEditSlotOp::ZeroSuppress => {
            emit_edit_zero_suppress_slot(env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::FloatAnchor => {
            scan.seen_sup_or_float = true;
            scan.in_float_prefix = true;
            scan.float_positions
                .push((scan.out_bytes.len(), env.false_i1));
            scan.out_bytes.push(env.space_c);
        }
        FastEditSlotOp::FloatDigit => {
            emit_edit_float_digit_slot(env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::DecimalPoint => {
            scan.in_float_prefix = false;
            scan.started = env.true_i1;
            let dec_c = emit_edit_i8_const(env.tpl.decimal_char, block, prog_ctx, state, loc);
            scan.out_bytes.push(dec_c);
        }
        FastEditSlotOp::GroupSep
        | FastEditSlotOp::InsertBlank
        | FastEditSlotOp::InsertZero
        | FastEditSlotOp::InsertSlash => {
            let lit_b = match slot {
                FastEditSlotOp::GroupSep => env.tpl.group_sep_char,
                FastEditSlotOp::InsertBlank => b' ',
                FastEditSlotOp::InsertZero => b'0',
                _ => b'/',
            };
            emit_edit_insertion_slot(lit_b, env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::FixedSignPlus => {
            scan.out_bytes.push(append_val(
                block,
                arith::select(env.is_neg, env.minus_c, env.plus_c, loc),
                prog_ctx.fallback_val,
            ));
        }
        FastEditSlotOp::FixedSignMinus => {
            scan.out_bytes.push(append_val(
                block,
                arith::select(env.is_neg, env.minus_c, env.space_c, loc),
                prog_ctx.fallback_val,
            ));
        }
        FastEditSlotOp::FixedCreditCr | FastEditSlotOp::FixedDebitDb => {
            let pair = if slot == FastEditSlotOp::FixedCreditCr {
                (b'C', b'R')
            } else {
                (b'D', b'B')
            };
            emit_edit_cr_db_slot(pair, env, scan, block, prog_ctx, state, loc);
        }
        FastEditSlotOp::FixedCurrencyByte(b) => {
            scan.out_bytes
                .push(emit_edit_i8_const(b, block, prog_ctx, state, loc));
        }
    }
}

/// Evaluates all `FastEditSlotOp` instructions in `env.tpl.slots` into a `NumericEditScanState`.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn emit_edit_template_slots<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> NumericEditScanState<'ctx, 'b> {
    let mut scan = NumericEditScanState {
        out_bytes: Vec::with_capacity(usize::from(env.tpl.expected_byte_len)),
        float_positions: Vec::new(),
        started: env.false_i1,
        seen_sup_or_float: false,
        in_float_prefix: false,
        dig_idx: 0,
    };
    for &slot in &env.tpl.slots {
        emit_edit_single_slot(slot, env, &mut scan, block, prog_ctx, state, loc);
    }
    scan
}

/// Overlays any active floating sign or currency symbol at the rightmost suppressed `scan.float_positions` slot.
///
/// # Arguments
///
/// * `env` - Pre-computed edit SSA environment.
/// * `scan` - Mutable output byte and floating-position accumulator.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
fn apply_floating_edit_symbol<'ctx, 'b, 'e: 'b>(
    env: &NumericEditSsaEnv<'_, 'ctx, 'b>,
    scan: &mut NumericEditScanState<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let float_byte_opt = match env.tpl.float_sym {
        FastFloatSymbol::None => None,
        FastFloatSymbol::SignPlusOrMinus => Some(append_val(
            block,
            arith::select(env.is_neg, env.minus_c, env.plus_c, loc),
            prog_ctx.fallback_val,
        )),
        FastFloatSymbol::SignMinusOrSpace => Some(append_val(
            block,
            arith::select(env.is_neg, env.minus_c, env.space_c, loc),
            prog_ctx.fallback_val,
        )),
        FastFloatSymbol::AsciiCurrency(b) => {
            Some(emit_edit_i8_const(b, block, prog_ctx, state, loc))
        }
    };
    if let Some(float_b) = float_byte_opt {
        for (idx, &(out_pos, cur_started)) in scan.float_positions.iter().enumerate() {
            let next_started = scan
                .float_positions
                .get(idx + 1)
                .map_or(env.true_i1, |&(_, ns)| ns);
            let not_cur = append_val(
                block,
                arith::xori(cur_started, env.true_i1, loc),
                prog_ctx.fallback_val,
            );
            let place_here = append_val(
                block,
                arith::andi(not_cur, next_started, loc),
                prog_ctx.fallback_val,
            );
            for slot_ref in scan.out_bytes.iter_mut().skip(out_pos).take(1) {
                *slot_ref = append_val(
                    block,
                    arith::select(place_here, float_b, *slot_ref, loc),
                    prog_ctx.fallback_val,
                );
            }
        }
    }
}

/// Emits branchless inline `i64`/`simd128` formatting for an eligible `1..=18`-digit `FastNumericEditTemplate`.
///
/// # Arguments
///
/// * `req` - Unpacked `i64` source value, scale delta, compiled template, and destination pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_inline_fast_numeric_edited_move<'ctx, 'b, 'e: 'b>(
    req: &FastNumericEditedMoveReq<'_, 'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let env = prepare_numeric_edit_ssa_env(req, block, prog_ctx, state, loc);
    let mut scan = emit_edit_template_slots(&env, block, prog_ctx, state, loc);
    apply_floating_edit_symbol(&env, &mut scan, block, prog_ctx, state, loc);
    emit_store_bytes_simd(&scan.out_bytes, req.dst_ptr, block, prog_ctx, state, loc);
}
