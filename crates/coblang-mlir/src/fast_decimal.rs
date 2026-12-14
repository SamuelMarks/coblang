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
    ModuleLowerState, ProgramLowerCtx, append_val, emit_fast_int_mod_rem, emit_i64,
    lower_place_view, lower_stmt_slice,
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
        inner: Box<FastDecimalExpr<'a>>,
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
        lhs: Box<FastDecimalExpr<'a>>,
        /// Right operand.
        rhs: Box<FastDecimalExpr<'a>>,
        /// Scale alignment plan.
        align: ScaleAlignPlan,
    },
    /// Exact fixed-point multiplication (`scale = lhs.scale + rhs.scale`, `max_digits = lhs.max_digits + rhs.max_digits`).
    Mul {
        /// Left operand.
        lhs: Box<FastDecimalExpr<'a>>,
        /// Right operand.
        rhs: Box<FastDecimalExpr<'a>>,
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
        dividend: Box<FastDecimalExpr<'a>>,
        /// Unscaled divisor (`<= 18` digits).
        divisor: Box<FastDecimalExpr<'a>>,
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
    pub(crate) fn new() -> Self {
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
        let _ = self.entries.remove(&item);
    }

    /// Inserts a live unpacked SSA register for `item`.
    ///
    /// # Arguments
    ///
    /// * `item` - Non-aliased scalar [`DataItemId`].
    /// * `entry` - Unpacked [`CachedFastDecimal`] SSA value and scale.
    pub(crate) fn insert(&mut self, item: DataItemId, entry: CachedFastDecimal<'ctx, 'b>) {
        let _ = self.entries.insert(item, entry);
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
            let _ = redefined.insert(target_id);
        }
        for dim in &it.dimensions {
            if let Some(odo_id) = dim.depending_on {
                let _ = redefined.insert(odo_id);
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
            let _ = out.insert(it.id);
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
            let byte_len = PackedByteLen::try_new(raw_bytes).ok()?;
            let sign_rule = match (unsigned_comp6, sign) {
                (Comp6Mode::UnsignedComp6, _) => PackedSignRule::UnsignedComp6NoSignNibble,
                (Comp6Mode::StandardComp3, Signedness::Signed) => PackedSignRule::SignedStandard,
                (Comp6Mode::StandardComp3, Signedness::Unsigned) => {
                    PackedSignRule::UnsignedStandardF
                }
            };
            Some((
                FastDecimalLoadKind::PackedBcd {
                    byte_len,
                    digits: *digits,
                    sign_rule,
                },
                scale.get(),
                digits.get(),
            ))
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
            let byte_len = PackedByteLen::try_new(raw_bytes).ok()?;
            let sign_rule = match (unsigned_comp6, sign) {
                (Comp6Mode::UnsignedComp6, _) => PackedSignRule::UnsignedComp6NoSignNibble,
                (Comp6Mode::StandardComp3, Signedness::Signed) => PackedSignRule::SignedStandard,
                (Comp6Mode::StandardComp3, Signedness::Unsigned) => {
                    PackedSignRule::UnsignedStandardF
                }
            };
            Some((
                FastDecimalStoreKind::PackedBcd {
                    byte_len,
                    digits: *digits,
                    sign_rule,
                },
                scale.get(),
                digits.get(),
            ))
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

/// Unpacks an unsigned `COMP-6` (no trailing sign nibble) byte array into an integer at `out_w`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `n_bytes` - Packed storage byte length.
/// * `d_cnt` - Declared decimal digit count.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, COMP-6 byte/digit layout, width, and MLIR context."
)]
fn emit_unpack_comp6_unsigned<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    n_bytes: usize,
    d_cnt: u8,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let first_mode = if (d_cnt & 1) == 1 {
        LeadNibbleMode::MaskHighNibble
    } else {
        LeadNibbleMode::KeepBothNibbles
    };
    let mut limbs = Vec::with_capacity(n_bytes);
    let first_p =
        emit_load_and_decode_bcd_pair(ptr, 0, first_mode, out_w, block, prog_ctx, state, loc);
    limbs.push((first_p, if (d_cnt & 1) == 1 { 1 } else { 2 }));
    for idx in 1..n_bytes {
        let p = emit_load_and_decode_bcd_pair(
            ptr,
            idx,
            LeadNibbleMode::KeepBothNibbles,
            out_w,
            block,
            prog_ctx,
            state,
            loc,
        );
        limbs.push((p, 2));
    }
    emit_decimal_radix_tree_reduce(limbs, out_w, block, prog_ctx, state, loc)
}

/// Loads byte `idx` from `ptr` and decodes its BCD digit nibble pair into `out_w`.
///
/// # Arguments
///
/// * `ptr` - Base pointer (`!llvm.ptr`).
/// * `idx` - Zero-based byte offset.
/// * `mode` - Whether to mask the high nibble (`MaskHighNibble`) or decode both nibbles (`KeepBothNibbles`).
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, byte index, nibble decode mode, width, and MLIR context."
)]
fn emit_load_and_decode_bcd_pair<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    idx: usize,
    mode: LeadNibbleMode,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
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
    match mode {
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
/// outlining `19..=37`-digit unpacks into a deduplicated module-private helper under [`FastDecimalLoweringPolicy`].
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `byte_len` - Packed storage byte length (`1..=19`).
/// * `digits` - Declared decimal digit count (`1..=37`).
/// * `sign_rule` - `SignedStandard`, `UnsignedStandardF`, or `UnsignedComp6NoSignNibble`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, BCD layout descriptors, and MLIR emission context."
)]
pub(crate) fn emit_unpack_comp3_to_int<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_len: PackedByteLen,
    digits: DigitCount,
    sign_rule: PackedSignRule,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let d_cnt = digits.get();
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state.decimal_policy.should_outline_codec_digits(d_cnt) {
        let key = OutlinedDecimalHelperKey::UnpackPackedBcd {
            byte_len,
            digits,
            sign_rule,
        };
        let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), out_w.bit_width()).into();
        let res =
            emit_call_outlined_decimal_helper(key, &[ptr], &[out_ty], block, prog_ctx, state, loc);
        let val = res.first().copied().unwrap_or(prog_ctx.fallback_val);
        return (val, out_w);
    }
    emit_unpack_comp3_to_int_inline(
        ptr, byte_len, digits, sign_rule, block, prog_ctx, state, loc,
    )
}

/// Emits unrolled inline BCD (`COMP-3` / `PACKED-DECIMAL` / `COMP-6`) unpacking into a signed `i64` or `i128` SSA integer.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `byte_len` - Packed storage byte length (`1..=19`).
/// * `digits` - Declared decimal digit count (`1..=37`).
/// * `sign_rule` - `SignedStandard`, `UnsignedStandardF`, or `UnsignedComp6NoSignNibble`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, BCD layout descriptors, and MLIR emission context."
)]
fn emit_unpack_comp3_to_int_inline<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_len: PackedByteLen,
    digits: DigitCount,
    sign_rule: PackedSignRule,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, FastNumericWidth) {
    let raw = state.ctx.raw();
    let n_bytes = usize::from(byte_len.get());
    let d_cnt = digits.get();
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if sign_rule == PackedSignRule::UnsignedComp6NoSignNibble {
        let acc =
            emit_unpack_comp6_unsigned(ptr, n_bytes, d_cnt, out_w, block, prog_ctx, state, loc);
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
        let p = emit_load_and_decode_bcd_pair(ptr, idx, mode, out_w, block, prog_ctx, state, loc);
        limbs.push((p, 2));
    }
    let last_b = emit_load_packed_byte(ptr, n_bytes.saturating_sub(1), block, prog_ctx, state, loc);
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
    if !sign_rule.is_signed() {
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
/// * `lanes` - Number of vector lanes (`2`, `4`, `8`, or `16`).
/// * `bits` - Lane integer bit width (`8`, `16`, `32`, or `64`).
/// * `vec_ty` - Parsed MLIR vector [`Type`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes scalar constant, vector lane/bit geometry, parsed vector type, and MLIR context."
)]
fn emit_vec_splat_const<'ctx, 'b, 'e: 'b>(
    val: i64,
    lanes: u8,
    bits: u8,
    vec_ty: Type<'ctx>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let spec = format!("dense<{val}> : vector<{lanes}xi{bits}>");
    let attr = Attribute::parse(raw, &spec)
        .unwrap_or(IntegerAttribute::new(IntegerType::new(raw, 64).into(), 0).into());
    let op = OperationBuilder::new("arith.constant", loc)
        .add_attributes(&[(Identifier::new(raw, "value"), attr)])
        .add_results(&[vec_ty])
        .build()
        .unwrap_or(llvm::unreachable(loc));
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
    let op = OperationBuilder::new("llvm.shufflevector", loc)
        .add_operands(&[vec, vec])
        .add_attributes(&[(Identifier::new(raw, "mask"), mask_attr)])
        .add_results(&[out_vec_ty])
        .build()
        .unwrap_or(llvm::unreachable(loc));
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
    let op = OperationBuilder::new("llvm.extractelement", loc)
        .add_operands(&[vec, idx_v])
        .add_results(&[elem_ty])
        .build()
        .unwrap_or(llvm::unreachable(loc));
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
    let mask_0f = emit_vec_splat_const(0x0F, 8, 8, v8i8, block, prog_ctx, state, loc);
    let splat_10 = emit_vec_splat_const(10, 8, 8, v8i8, block, prog_ctx, state, loc);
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
    let c10_16 = emit_vec_splat_const(10, 4, 16, v4i16, block, prog_ctx, state, loc);
    let ev16_mul = append_val(block, arith::muli(ev16, c10_16, loc), prog_ctx.fallback_val);
    let p4 = append_val(
        block,
        arith::addi(ev16_mul, od16, loc),
        prog_ctx.fallback_val,
    );

    let w32 = append_val(block, arith::extui(p4, v4i32, loc), prog_ctx.fallback_val);
    let ev32 = emit_vec_self_shuffle(w32, &[0, 2], v2i32, block, prog_ctx, state, loc);
    let od32 = emit_vec_self_shuffle(w32, &[1, 3], v2i32, block, prog_ctx, state, loc);
    let c100_32 = emit_vec_splat_const(100, 2, 32, v2i32, block, prog_ctx, state, loc);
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
    let mask_0f = emit_vec_splat_const(0x0F, 16, 8, v16i8, block, prog_ctx, state, loc);
    let splat_10 = emit_vec_splat_const(10, 16, 8, v16i8, block, prog_ctx, state, loc);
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
    let c10_16 = emit_vec_splat_const(10, 8, 16, v8i16, block, prog_ctx, state, loc);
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
    let c100_32 = emit_vec_splat_const(100, 4, 32, v4i32, block, prog_ctx, state, loc);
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
    let c10000_64 = emit_vec_splat_const(10_000, 2, 64, v2i64, block, prog_ctx, state, loc);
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

/// Appends plain zoned digit limbs from `ptr[start_off .. start_off + count]` into `limbs`,
/// using 16-byte (`vector<16xi8>`) and 8-byte (`vector<8xi8>`) SIMD blocks whenever `count >= 8`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `range` - `(start_off, count)` contiguous plain-digit byte window.
/// * `out_w` - Target [`FastNumericWidth`].
/// * `limbs` - Mutable `(limb_val, digit_span)` accumulator list.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, plain-digit window, width, limb list, and MLIR emission context."
)]
fn append_plain_zoned_limbs_simd<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    range: (usize, usize),
    out_w: FastNumericWidth,
    limbs: &mut Vec<(Value<'ctx, 'b>, u8)>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (mut cur_off, mut rem) = range;
    while rem >= 16 {
        let v16 = emit_unpack_zoned_16_simd(ptr, cur_off, out_w, block, prog_ctx, state, loc);
        limbs.push((v16, 16));
        cur_off += 16;
        rem -= 16;
    }
    if rem >= 8 {
        let v8 = emit_unpack_zoned_8_simd(ptr, cur_off, out_w, block, prog_ctx, state, loc);
        limbs.push((v8, 8));
        cur_off += 8;
        rem -= 8;
    }
    for idx in 0..rem {
        let limb =
            emit_load_plain_zoned_limb(ptr, cur_off + idx, out_w, block, prog_ctx, state, loc);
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
        ptr,
        (0, usize::from(byte_len)),
        out_w,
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
        let undef_op = OperationBuilder::new("llvm.mlir.undef", loc)
            .add_results(&[vec_ty])
            .build()
            .unwrap_or(llvm::unreachable(loc));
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
            let ins_op = OperationBuilder::new("llvm.insertelement", loc)
                .add_operands(&[acc_vec, b_val, idx_v])
                .add_results(&[vec_ty])
                .build()
                .unwrap_or(llvm::unreachable(loc));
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
        let _ = block.append_operation(llvm::store(raw, acc_vec, c_ptr, loc, opts));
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
        let _ = block.append_operation(llvm::store(
            raw,
            b_val,
            b_ptr,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
    }
}
///
/// Packs `digits` `i8` nibbles + `is_neg` into `COMP-3` / `PACKED-DECIMAL` / `COMP-6` destination bytes at `dst_ptr`.
///
/// # Arguments
///
/// * `nibbles_msb` - Extracted `0..=9` `i8` nibbles from most-significant to least-significant (`len == digits`).
/// * `is_neg` - `i1` negative sign flag (already normalized to `false` when value is `0`).
/// * `sign_rule` - `SignedStandard`, `UnsignedStandardF`, or `UnsignedComp6NoSignNibble`.
/// * `dst_ptr` - Destination storage pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes extracted nibble slice, sign flag, BCD sign rule, destination pointer, and MLIR context."
)]
fn emit_pack_nibbles_to_comp3<'ctx, 'b, 'e: 'b>(
    nibbles_msb: &[Value<'ctx, 'b>],
    is_neg: Value<'ctx, 'b>,
    sign_rule: PackedSignRule,
    dst_ptr: Value<'ctx, 'b>,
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

    let mut all_nibbles = Vec::with_capacity(nibbles_msb.len() + 2);
    match sign_rule {
        PackedSignRule::UnsignedComp6NoSignNibble => {
            if (nibbles_msb.len() & 1) == 1 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(nibbles_msb);
        }
        PackedSignRule::UnsignedStandardF => {
            if (nibbles_msb.len() & 1) == 0 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(nibbles_msb);
            let f_nib = append_val(
                block,
                arith::constant(raw, IntegerAttribute::new(i8_ty, 0x0F).into(), loc),
                prog_ctx.fallback_val,
            );
            all_nibbles.push(f_nib);
        }
        PackedSignRule::SignedStandard => {
            if (nibbles_msb.len() & 1) == 0 {
                all_nibbles.push(z8);
            }
            all_nibbles.extend_from_slice(nibbles_msb);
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
                arith::select(is_neg, d_nib, c_nib, loc),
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
    emit_store_bytes_simd(&packed_bytes, dst_ptr, block, prog_ctx, state, loc);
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

/// Branchlessly decodes an ASCII or EBCDIC overpunch byte at `ptr + byte_idx` into `(digit_limb, raw_is_neg)`.
///
/// # Arguments
///
/// * `ptr` - Base storage pointer (`!llvm.ptr`).
/// * `byte_idx` - Zero-based byte offset of the sign-bearing digit.
/// * `dialect` - Active [`OverpunchDialect`].
/// * `out_w` - Target [`FastNumericWidth`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, byte offset, overpunch dialect, target width, and MLIR context."
)]
fn emit_decode_overpunch_limb<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    byte_idx: usize,
    dialect: OverpunchDialect,
    out_w: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let out_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), out_w.bit_width()).into();
    let b = emit_load_byte_at(ptr, byte_idx, block, prog_ctx, state, loc);
    let base_nib = emit_clamp_low_nibble_i8(b, block, prog_ctx, state, loc);
    if dialect == OverpunchDialect::EbcdicIbm {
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

/// Unpacks a signed or EBCDIC `USAGE DISPLAY` (`ZonedDisplay`) field into `(signed_val, raw_is_neg, out_w)`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `digits` - Declared decimal digit count (`1..=37`).
/// * `sign` - Sign placement and mode.
/// * `dialect` - Active [`OverpunchDialect`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, zoned layout triple, and MLIR emission context."
)]
pub(crate) fn emit_unpack_zoned_display<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    digits: DigitCount,
    sign: NumericSignSpec,
    dialect: OverpunchDialect,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth) {
    let out_w = if digits.get() <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    if state
        .decimal_policy
        .should_outline_codec_digits(digits.get())
    {
        let raw = state.ctx.raw();
        let out_ty: Type<'ctx> = IntegerType::new(raw, out_w.bit_width()).into();
        let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
        let key = OutlinedDecimalHelperKey::UnpackZonedDisplay {
            digits,
            sign,
            dialect,
        };
        let res = emit_call_outlined_decimal_helper(
            key,
            &[ptr],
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
    emit_unpack_zoned_display_inline(ptr, digits, sign, dialect, block, prog_ctx, state, loc)
}

/// Emits inline `USAGE DISPLAY` (`ZonedDisplay`) unpacking into `(signed_val, raw_is_neg, out_w)`.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `digits` - Declared decimal digit count (`1..=37`).
/// * `sign` - Sign placement and mode.
/// * `dialect` - Active [`OverpunchDialect`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes base pointer, zoned layout triple, and MLIR emission context."
)]
fn emit_unpack_zoned_display_inline<'ctx, 'b, 'e: 'b>(
    ptr: Value<'ctx, 'b>,
    digits: DigitCount,
    sign: NumericSignSpec,
    dialect: OverpunchDialect,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth) {
    let raw = state.ctx.raw();
    let d_cnt = usize::from(digits.get());
    let out_w = if d_cnt <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    };
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let mut raw_is_neg = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    let last_idx = d_cnt - 1;
    let digit_base = usize::from(sign == NumericSignSpec::SeparateLeading);
    let mut limbs = Vec::with_capacity(d_cnt);
    match sign {
        NumericSignSpec::EmbeddedLeading => {
            let (dig, neg) = emit_decode_overpunch_limb(
                ptr, digit_base, dialect, out_w, block, prog_ctx, state, loc,
            );
            raw_is_neg = neg;
            limbs.push((dig, 1));
            append_plain_zoned_limbs_simd(
                ptr,
                (digit_base + 1, d_cnt.saturating_sub(1)),
                out_w,
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
        NumericSignSpec::EmbeddedTrailing => {
            append_plain_zoned_limbs_simd(
                ptr,
                (digit_base, d_cnt.saturating_sub(1)),
                out_w,
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
            let (dig, neg) = emit_decode_overpunch_limb(
                ptr,
                digit_base + last_idx,
                dialect,
                out_w,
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
            append_plain_zoned_limbs_simd(
                ptr,
                (digit_base, d_cnt),
                out_w,
                &mut limbs,
                block,
                prog_ctx,
                state,
                loc,
            );
        }
    }
    if matches!(
        sign,
        NumericSignSpec::SeparateLeading | NumericSignSpec::SeparateTrailing
    ) {
        let sign_idx = if sign == NumericSignSpec::SeparateLeading {
            0
        } else {
            d_cnt
        };
        raw_is_neg =
            emit_decode_separate_sign_bit(ptr, sign_idx, dialect, block, prog_ctx, state, loc);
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

/// Packs `digits` `i8` nibbles (`0..=9`) plus `pack_neg` into a signed or EBCDIC `USAGE DISPLAY` (`ZonedDisplay`) buffer.
///
/// # Arguments
///
/// * `nibbles_msb` - Extracted `0..=9` `i8` nibbles from most-significant to least-significant (`len >= 1`).
/// * `pack_neg` - `i1` physical negative sign flag.
/// * `sign` - Sign placement and mode.
/// * `dialect` - Active [`OverpunchDialect`].
/// * `dst_ptr` - Destination storage pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes extracted nibble slice, physical sign flag, zoned layout, destination pointer, and MLIR context."
)]
fn emit_pack_nibbles_to_zoned_display<'ctx, 'b, 'e: 'b>(
    nibbles_msb: &[Value<'ctx, 'b>],
    pack_neg: Value<'ctx, 'b>,
    sign: NumericSignSpec,
    dialect: OverpunchDialect,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let zero_u8 = dialect.zero_digit_byte();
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
        let (plus_u8, minus_u8) = dialect.separate_sign_bytes();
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
            arith::select(pack_neg, minus_c, plus_c, loc),
            prog_ctx.fallback_val,
        )
    };

    let last_idx = nibbles_msb.len() - 1;
    let mut out_bytes = Vec::with_capacity(nibbles_msb.len() + 1);
    if sign == NumericSignSpec::SeparateLeading {
        out_bytes.push(make_sep_sign());
    }
    for (idx, &nib) in nibbles_msb.iter().enumerate() {
        let byte_val = match sign {
            NumericSignSpec::EmbeddedLeading if idx == 0 => {
                emit_encode_overpunch_byte(nib, pack_neg, dialect, block, prog_ctx, state, loc)
            }
            NumericSignSpec::EmbeddedTrailing if idx == last_idx => {
                emit_encode_overpunch_byte(nib, pack_neg, dialect, block, prog_ctx, state, loc)
            }
            _ => append_val(block, arith::addi(nib, zero_ch, loc), prog_ctx.fallback_val),
        };
        out_bytes.push(byte_val);
    }
    if sign == NumericSignSpec::SeparateTrailing {
        out_bytes.push(make_sep_sign());
    }
    emit_store_bytes_simd(&out_bytes, dst_ptr, block, prog_ctx, state, loc);
}

/// Evaluates a [`FastDecimalExpr`] into a signed SSA integer at `target_width` (`i64`, `i128`, or `i256`).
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
/// Propagates [`coblang_common::CoblangError`] if place view lowering fails.
#[expect(
    clippy::too_many_lines,
    reason = "Exhaustive recursive lowering of all 6 FastDecimalExpr variants with SSA register cache lookup."
)]
pub(crate) fn eval_fast_decimal_expr<'ctx, 'b, 'e: 'b>(
    expr: &FastDecimalExpr<'_>,
    target_width: FastNumericWidth,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let raw = state.ctx.raw();
    match expr {
        FastDecimalExpr::Const { mantissa, .. } => {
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
            if *mantissa < 0 {
                let z =
                    emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
                Ok(append_val(
                    block,
                    arith::subi(z, pos_v, loc),
                    prog_ctx.fallback_val,
                ))
            } else {
                Ok(pos_v)
            }
        }
        FastDecimalExpr::Load {
            place, kind, scale, ..
        } => {
            if place.subscripts.is_empty() {
                if let Some(cached) = bb_cache.get_matching(place.item, *scale) {
                    return Ok(coerce_signed_width(
                        cached.signed_val,
                        cached.width,
                        target_width,
                        block,
                        prog_ctx,
                        state,
                        loc,
                    ));
                }
                if let Some(hoisted) = prog_ctx
                    .hoisted_loop_decimals
                    .borrow()
                    .get(&place.item)
                    .copied()
                    .filter(|h| h.scale == *scale)
                {
                    let slot_ty: Type<'ctx> =
                        IntegerType::new(raw, hoisted.width.bit_width()).into();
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
                        target_width,
                        block,
                        prog_ctx,
                        state,
                        loc,
                    ));
                }
            }
            let pv = lower_place_view(place, block, prog_ctx, state)?;
            let (val, _) = emit_load_fast_decimal_from_ptr(
                pv.ptr,
                *kind,
                target_width,
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok(val)
        }
        FastDecimalExpr::Neg { inner, .. } => {
            let v =
                eval_fast_decimal_expr(inner, target_width, bb_cache, block, prog_ctx, state, loc)?;
            let z = emit_uint256_const(Uint256::ZERO, target_width, block, prog_ctx, state, loc);
            Ok(append_val(
                block,
                arith::subi(z, v, loc),
                prog_ctx.fallback_val,
            ))
        }
        FastDecimalExpr::AddSub {
            kind,
            lhs,
            rhs,
            align,
        } => {
            let mut lv =
                eval_fast_decimal_expr(lhs, target_width, bb_cache, block, prog_ctx, state, loc)?;
            let mut rv =
                eval_fast_decimal_expr(rhs, target_width, bb_cache, block, prog_ctx, state, loc)?;
            if align.lhs_scale_up > 0 {
                let f = emit_pow10_const(
                    align.lhs_scale_up,
                    target_width,
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                lv = append_val(block, arith::muli(lv, f, loc), prog_ctx.fallback_val);
            }
            if align.rhs_scale_up > 0 {
                let f = emit_pow10_const(
                    align.rhs_scale_up,
                    target_width,
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                rv = append_val(block, arith::muli(rv, f, loc), prog_ctx.fallback_val);
            }
            let op = match kind {
                AddSubKind::Add => arith::addi(lv, rv, loc),
                AddSubKind::Sub => arith::subi(lv, rv, loc),
            };
            Ok(append_val(block, op, prog_ctx.fallback_val))
        }
        FastDecimalExpr::Mul { lhs, rhs, .. } => {
            let lv =
                eval_fast_decimal_expr(lhs, target_width, bb_cache, block, prog_ctx, state, loc)?;
            let rv =
                eval_fast_decimal_expr(rhs, target_width, bb_cache, block, prog_ctx, state, loc)?;
            Ok(append_val(
                block,
                arith::muli(lv, rv, loc),
                prog_ctx.fallback_val,
            ))
        }
        FastDecimalExpr::IntModRem {
            semantics,
            dividend,
            divisor,
            ..
        } => {
            let i64_ty: Type<'ctx> = IntegerType::new(raw, 64).into();
            let lv = eval_fast_decimal_expr(
                dividend,
                FastNumericWidth::Bits64,
                bb_cache,
                block,
                prog_ctx,
                state,
                loc,
            )?;
            let rv = eval_fast_decimal_expr(
                divisor,
                FastNumericWidth::Bits64,
                bb_cache,
                block,
                prog_ctx,
                state,
                loc,
            )?;
            let rem64 = emit_fast_int_mod_rem(
                (lv, rv),
                *semantics,
                None,
                FastIntWidth::I64,
                i64_ty,
                block,
                prog_ctx,
                state,
                loc,
            )?;
            Ok(coerce_signed_width(
                rem64,
                FastNumericWidth::Bits64,
                target_width,
                block,
                prog_ctx,
                state,
                loc,
            ))
        }
    }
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
        let _ = then_blk.append_operation(scf::r#yield(&[q128_ext], loc));

        let else_reg = Region::new();
        let else_blk = else_reg.append_block(Block::new(&[]));
        let q256 = append_val(
            &else_blk,
            arith::divui(num_mag, safe_den, loc),
            prog_ctx.fallback_val,
        );
        let _ = else_blk.append_operation(scf::r#yield(&[q256], loc));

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

/// Emits the `i1` increment predicate for ISO `NEAREST-EVEN` (banker's) rounding.
///
/// # Arguments
///
/// * `qr_den` - `(q_mag, r_mag, safe_den)` unsigned SSA values at `width`.
/// * `rem_nz` - `i1` predicate indicating `r_mag != 0`.
/// * `z_w` - Zero constant at `width`.
/// * `width` - Evaluation SSA width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes quotient/remainder/divisor triple, remainder predicate, width, and MLIR context."
)]
fn emit_nearest_even_increment_cond<'ctx, 'b, 'e: 'b>(
    qr_den: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    rem_nz: Value<'ctx, 'b>,
    z_w: Value<'ctx, 'b>,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let (q_mag, r_mag, safe_den) = qr_den;
    let raw = state.ctx.raw();
    let rem_comp = append_val(
        block,
        arith::subi(safe_den, r_mag, loc),
        prog_ctx.fallback_val,
    );
    let gt_half = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ugt, r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    let eq_half = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, r_mag, rem_comp, loc),
        prog_ctx.fallback_val,
    );
    let one_w = emit_uint256_const(Uint256::ONE, width, block, prog_ctx, state, loc);
    let q_bit = append_val(block, arith::andi(q_mag, one_w, loc), prog_ctx.fallback_val);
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

/// Applies all 8 ISO/IEC 1989:2023 [`HirRounding`] modes to `(q_mag, r_mag, safe_den, true_neg)`,
/// returning `(rounded_mag, prohibited_err_i1)`.
///
/// # Arguments
///
/// * `qr_den` - `(q_mag, r_mag, safe_den)` unsigned SSA values at `width`.
/// * `true_neg` - `i1` algebraic negative flag of the unrounded rational value.
/// * `rounding` - Target [`HirRounding`] mode.
/// * `width` - Evaluation width.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes quotient/remainder/divisor triple, sign, rounding mode, width, and MLIR context."
)]
fn emit_apply_iso_rounding<'ctx, 'b, 'e: 'b>(
    qr_den: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    true_neg: Value<'ctx, 'b>,
    rounding: HirRounding,
    width: FastNumericWidth,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> (Value<'ctx, 'b>, Value<'ctx, 'b>) {
    let (q_mag, r_mag, safe_den) = qr_den;
    let raw = state.ctx.raw();
    let work_ty: Type<'ctx> = IntegerType::new(raw, width.bit_width()).into();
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
    let z_w = emit_uint256_const(Uint256::ZERO, width, block, prog_ctx, state, loc);
    let rem_nz = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, r_mag, z_w, loc),
        prog_ctx.fallback_val,
    );

    let inc_i1 = match rounding {
        HirRounding::Truncate => return (q_mag, false_i1),
        HirRounding::Prohibited => return (q_mag, rem_nz),
        HirRounding::AwayFromZero => rem_nz,
        HirRounding::TowardGreater => {
            let is_pos = append_val(
                block,
                arith::xori(true_neg, true_i1, loc),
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
            arith::andi(rem_nz, true_neg, loc),
            prog_ctx.fallback_val,
        ),
        HirRounding::NearestAwayFromZero => {
            let rem_comp = append_val(
                block,
                arith::subi(safe_den, r_mag, loc),
                prog_ctx.fallback_val,
            );
            let ge_half = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Uge, r_mag, rem_comp, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::andi(rem_nz, ge_half, loc),
                prog_ctx.fallback_val,
            )
        }
        HirRounding::NearestTowardZero => {
            let rem_comp = append_val(
                block,
                arith::subi(safe_den, r_mag, loc),
                prog_ctx.fallback_val,
            );
            let gt_half = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Ugt, r_mag, rem_comp, loc),
                prog_ctx.fallback_val,
            );
            append_val(
                block,
                arith::andi(rem_nz, gt_half, loc),
                prog_ctx.fallback_val,
            )
        }
        HirRounding::NearestEven => emit_nearest_even_increment_cond(
            qr_den, rem_nz, z_w, width, block, prog_ctx, state, loc,
        ),
    };
    let inc_w = append_val(
        block,
        arith::extui(inc_i1, work_ty, loc),
        prog_ctx.fallback_val,
    );
    let rounded = append_val(block, arith::addi(q_mag, inc_w, loc), prog_ctx.fallback_val);
    (rounded, false_i1)
}

/// Evaluates `plan.rhs` and rescales/rounds to `plan.dst_scale`, returning `(rounded_mag, true_neg_i1, div_zero_i1, prohibited_err_i1, eval_width)`.
///
/// # Arguments
///
/// * `plan` - Classified [`FastDecimalArithPlan`].
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_lines,
    reason = "Lowers both scaled non-division expressions and top-level scaled division with sign/zero guards."
)]
fn eval_and_round_plan_rhs<'ctx, 'b, 'e: 'b>(
    plan: &FastDecimalArithPlan<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    FastNumericWidth,
)> {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );

    match &plan.rhs {
        FastDecimalRhs::Expr { expr, eval_width } => {
            let w = *eval_width;
            let raw_v = eval_fast_decimal_expr(expr, w, bb_cache, block, prog_ctx, state, loc)?;
            let z_w = emit_uint256_const(Uint256::ZERO, w, block, prog_ctx, state, loc);
            let is_neg = append_val(
                block,
                arith::cmpi(raw, CmpiPredicate::Slt, raw_v, z_w, loc),
                prog_ctx.fallback_val,
            );
            let neg_v = append_val(block, arith::subi(z_w, raw_v, loc), prog_ctx.fallback_val);
            let mag = append_val(
                block,
                arith::select(is_neg, neg_v, raw_v, loc),
                prog_ctx.fallback_val,
            );
            let (es, _) = expr.scale_and_digits();
            let diff = i32::from(plan.dst_scale) - i32::from(es);
            match diff.cmp(&0) {
                core::cmp::Ordering::Equal => Ok((mag, is_neg, false_i1, false_i1, w)),
                core::cmp::Ordering::Greater => {
                    let up = u8::try_from(diff).unwrap_or(0);
                    let f = emit_pow10_const(up, w, block, prog_ctx, state, loc);
                    let scaled = append_val(block, arith::muli(mag, f, loc), prog_ctx.fallback_val);
                    Ok((scaled, is_neg, false_i1, false_i1, w))
                }
                core::cmp::Ordering::Less => {
                    let drop = u8::try_from(-diff).unwrap_or(0);
                    if w != FastNumericWidth::Bits64
                        && state
                            .decimal_policy
                            .should_outline_digits(w.max_safe_digits())
                    {
                        let w_ty: Type<'ctx> = IntegerType::new(raw, w.bit_width()).into();
                        let res = emit_call_outlined_decimal_helper(
                            OutlinedDecimalHelperKey::UdivRemPow10Rounded {
                                width: w,
                                exp: drop,
                                rounding: plan.rounding,
                            },
                            &[mag, is_neg],
                            &[w_ty, i1_ty],
                            block,
                            prog_ctx,
                            state,
                            loc,
                        );
                        let rounded = res.first().copied().unwrap_or(prog_ctx.fallback_val);
                        let proh = res.get(1).copied().unwrap_or(false_i1);
                        return Ok((rounded, is_neg, false_i1, proh, w));
                    }
                    let den = emit_pow10_const(drop, w, block, prog_ctx, state, loc);
                    let (q_mag, r_mag) = if w == FastNumericWidth::Bits128 {
                        emit_udiv_rem_u128_by_pow10(mag, drop, block, prog_ctx, state, loc)
                    } else {
                        emit_unsigned_div_rem(mag, den, w, block, prog_ctx, state, loc)
                    };
                    let (rounded, proh) = emit_apply_iso_rounding(
                        (q_mag, r_mag, den),
                        is_neg,
                        plan.rounding,
                        w,
                        block,
                        prog_ctx,
                        state,
                        loc,
                    );
                    Ok((rounded, is_neg, false_i1, proh, w))
                }
            }
        }
        FastDecimalRhs::TopDiv {
            dividend,
            divisor,
            scale_shift,
            eval_width,
        } => {
            let w = *eval_width;
            let num_s = eval_fast_decimal_expr(dividend, w, bb_cache, block, prog_ctx, state, loc)?;
            let den_s = eval_fast_decimal_expr(divisor, w, bb_cache, block, prog_ctx, state, loc)?;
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
            match scale_shift.cmp(&0) {
                core::cmp::Ordering::Equal => {}
                core::cmp::Ordering::Greater => {
                    let up = u8::try_from(*scale_shift).unwrap_or(0);
                    let f = emit_pow10_const(up, w, block, prog_ctx, state, loc);
                    num_mag =
                        append_val(block, arith::muli(num_mag, f, loc), prog_ctx.fallback_val);
                }
                core::cmp::Ordering::Less => {
                    let down = u8::try_from(-*scale_shift).unwrap_or(0);
                    let f = emit_pow10_const(down, w, block, prog_ctx, state, loc);
                    safe_den =
                        append_val(block, arith::muli(safe_den, f, loc), prog_ctx.fallback_val);
                }
            }
            let true_neg = append_val(
                block,
                arith::xori(num_neg, den_neg, loc),
                prog_ctx.fallback_val,
            );
            if w != FastNumericWidth::Bits64
                && state
                    .decimal_policy
                    .should_outline_digits(w.max_safe_digits())
            {
                let w_ty: Type<'ctx> = IntegerType::new(raw, w.bit_width()).into();
                let res = emit_call_outlined_decimal_helper(
                    OutlinedDecimalHelperKey::TopDivRemRounded {
                        width: w,
                        rounding: plan.rounding,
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
                return Ok((rounded, true_neg, div_zero, proh, w));
            }
            let (q_mag, r_mag) =
                emit_unsigned_div_rem(num_mag, safe_den, w, block, prog_ctx, state, loc);
            let (rounded, proh) = emit_apply_iso_rounding(
                (q_mag, r_mag, safe_den),
                true_neg,
                plan.rounding,
                w,
                block,
                prog_ctx,
                state,
                loc,
            );
            Ok((rounded, true_neg, div_zero, proh, w))
        }
    }
}

/// Checks hardware min/max bounds for `COMP-5` / `BinaryNoTrunc` destinations and narrows to `store_w`.
///
/// # Arguments
///
/// * `rounded_mag` - Unsigned rounded magnitude at `eval_w`.
/// * `eff_neg` - Effective `i1` negative sign flag (`false` when unsigned destination strips sign).
/// * `widths` - `(eval_w, store_w)` evaluation and storage SSA widths.
/// * `bounds` - `(byte_width, sign)` hardware layout parameters.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes rounded magnitude, sign, SSA widths, hardware bounds, and MLIR context."
)]
fn check_and_wrap_full_binary_store<'ctx, 'b, 'e: 'b>(
    rounded_mag: Value<'ctx, 'b>,
    eff_neg: Value<'ctx, 'b>,
    widths: (FastNumericWidth, FastNumericWidth),
    bounds: (u8, Signedness),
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
    let (eval_w, store_w) = widths;
    let (byte_width, sign) = bounds;
    let raw = state.ctx.raw();
    let store_ty: Type<'ctx> = IntegerType::new(raw, store_w.bit_width()).into();
    let (min_i128, max_i128) = hardware_bounds(byte_width, sign).unwrap_or((0, 0));
    let z_eval = emit_uint256_const(Uint256::ZERO, eval_w, block, prog_ctx, state, loc);
    let neg_eval = append_val(
        block,
        arith::subi(z_eval, rounded_mag, loc),
        prog_ctx.fallback_val,
    );
    let signed_eval = append_val(
        block,
        arith::select(eff_neg, neg_eval, rounded_mag, loc),
        prog_ctx.fallback_val,
    );
    let min_mag = min_i128.unsigned_abs();
    let min_pos = emit_uint256_const(
        Uint256::from_limbs([
            u64::try_from(min_mag & u128::from(u64::MAX)).unwrap_or(0),
            u64::try_from(min_mag >> 64).unwrap_or(0),
            0,
            0,
        ]),
        eval_w,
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
    let max_mag = max_i128.unsigned_abs();
    let max_c = emit_uint256_const(
        Uint256::from_limbs([
            u64::try_from(max_mag & u128::from(u64::MAX)).unwrap_or(0),
            u64::try_from(max_mag >> 64).unwrap_or(0),
            0,
            0,
        ]),
        eval_w,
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
    let mag_store = if eval_w == store_w {
        rounded_mag
    } else {
        append_val(
            block,
            arith::trunci(rounded_mag, store_ty, loc),
            prog_ctx.fallback_val,
        )
    };
    let signed_store =
        coerce_signed_width(signed_eval, eval_w, store_w, block, prog_ctx, state, loc);
    (mag_store, eff_neg, ov, signed_store)
}

/// Checks target capacity / hardware bounds and computes `(wrapped_mag_at_store_w, final_neg_i1, overflow_i1, signed_at_store_w)`.
///
/// # Arguments
///
/// * `rounded_mag` - Unsigned rounded magnitude at `eval_w`.
/// * `true_neg` - `i1` algebraic negative flag before unsigned destination stripping.
/// * `eval_w` - Evaluation SSA width (`Bits64`, `Bits128`, or `Bits256`).
/// * `dst_kind` - Target [`FastDecimalStoreKind`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes rounded magnitude, sign, evaluation width, destination kind, and MLIR context."
)]
fn check_and_wrap_store_value<'ctx, 'b, 'e: 'b>(
    rounded_mag: Value<'ctx, 'b>,
    true_neg: Value<'ctx, 'b>,
    eval_w: FastNumericWidth,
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
    let store_ty: Type<'ctx> = IntegerType::new(raw, store_w.bit_width()).into();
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
            true_neg
        } else {
            false_i1
        };
        return check_and_wrap_full_binary_store(
            rounded_mag,
            eff_neg,
            (eval_w, store_w),
            (byte_width, sign),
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
    let cap_eval = emit_pow10_const(dst_digits, eval_w, block, prog_ctx, state, loc);
    let ov = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Uge, rounded_mag, cap_eval, loc),
        prog_ctx.fallback_val,
    );
    let wrapped_eval = if eval_w == FastNumericWidth::Bits128 {
        if state.decimal_policy.should_outline_digits(dst_digits) {
            let i128_ty: Type<'ctx> = IntegerType::new(raw, 128).into();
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
    };
    let mag_store = if eval_w == store_w {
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
        append_val(block, arith::andi(true_neg, nz, loc), prog_ctx.fallback_val)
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
    let _ = pow10_i128;
    (mag_store, final_neg, ov, signed_store)
}

/// Unpacks any [`FastDecimalLoadKind`] at `ptr` into `(signed_val_at_target_width, raw_is_neg_i1)`.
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
    let target_ty: Type<'ctx> = IntegerType::new(raw, target_width.bit_width()).into();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let false_i1 = append_val(
        block,
        arith::constant(raw, IntegerAttribute::new(i1_ty, 0).into(), loc),
        prog_ctx.fallback_val,
    );
    match kind {
        FastDecimalLoadKind::BinaryNative { byte_width, sign } => {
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
        FastDecimalLoadKind::PackedBcd {
            byte_len,
            digits,
            sign_rule,
        } => {
            let (v, w) = emit_unpack_comp3_to_int(
                ptr, byte_len, digits, sign_rule, block, prog_ctx, state, loc,
            );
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
            let (v, raw_neg, w) =
                emit_unpack_zoned_display(ptr, digits, sign, dialect, block, prog_ctx, state, loc);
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
    let pv = lower_place_view(place, block, prog_ctx, state)?;
    Ok(emit_load_fast_decimal_from_ptr(
        pv.ptr,
        kind,
        target_width,
        block,
        prog_ctx,
        state,
        loc,
    ))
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
    let (cur_v, raw_neg, w) =
        emit_unpack_zoned_display(dst_ptr, digits, sign, dialect, block, prog_ctx, state, loc);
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

/// Resolves the physical sign bit (`pack_neg`) for a destination store, honoring [`ZonedZeroSignPolicy`]
/// on signed `ZonedDisplay` targets (`-0` on high-order modulo truncation and in-place `-0` preservation).
///
/// # Arguments
///
/// * `plan` - Active [`FastDecimalArithPlan`].
/// * `rounded_info` - `(rounded_mag, true_neg, eval_w)` prior to high-order modulo wrapping.
/// * `alg_neg` - Algebraic negative flag (`true_neg && mag_store != 0`).
/// * `dst_ptr` - Destination byte pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Combines arithmetic plan, pre-wrap rounded value, algebraic sign, destination pointer, and MLIR context."
)]
fn emit_resolve_store_pack_neg<'ctx, 'b, 'e: 'b>(
    plan: &FastDecimalArithPlan<'_>,
    rounded_info: (Value<'ctx, 'b>, Value<'ctx, 'b>, FastNumericWidth),
    alg_neg: Value<'ctx, 'b>,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let FastDecimalStoreKind::ZonedDisplay {
        digits,
        sign,
        dialect,
    } = plan.dst_kind
    else {
        return alg_neg;
    };
    if sign == NumericSignSpec::Unsigned
        || plan.zero_sign_policy == ZonedZeroSignPolicy::MovePositiveZero
    {
        return alg_neg;
    }
    let (rounded_mag, true_neg, eval_w) = rounded_info;
    let raw = state.ctx.raw();
    let z_eval = emit_uint256_const(Uint256::ZERO, eval_w, block, prog_ctx, state, loc);
    let rounded_nz = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Ne, rounded_mag, z_eval, loc),
        prog_ctx.fallback_val,
    );
    let mod_neg = append_val(
        block,
        arith::andi(true_neg, rounded_nz, loc),
        prog_ctx.fallback_val,
    );
    if plan.zero_sign_policy != ZonedZeroSignPolicy::ArithPreserveExistingNegZero {
        return mod_neg;
    }
    let rounded_is_z = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Eq, rounded_mag, z_eval, loc),
        prog_ctx.fallback_val,
    );
    let was_nz = emit_load_zoned_dst_was_neg_zero(
        plan.dst_place,
        (digits, sign, dialect),
        dst_ptr,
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

/// Emits physical memory store of `(mag_store, pack_neg, signed_store)` into `dst_ptr` according to `dst_kind`.
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg, signed_store)` at `dst_kind.stored_width()`.
/// * `dst_kind` - Destination [`FastDecimalStoreKind`].
/// * `dst_ptr` - Destination memory pointer.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_lines,
    reason = "Dispatches inline vs. module-outlined stores across all 4 FastDecimalStoreKind codecs."
)]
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
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    match dst_kind {
        FastDecimalStoreKind::BinaryNative { byte_width, .. } => {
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
            let _ = block.append_operation(llvm::store(
                raw,
                out_v,
                dst_ptr,
                loc,
                llvm::LoadStoreOptions::new(),
            ));
        }
        FastDecimalStoreKind::PackedBcd {
            digits, sign_rule, ..
        } => {
            if state
                .decimal_policy
                .should_outline_codec_digits(digits.get())
            {
                let _ = emit_call_outlined_decimal_helper(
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
                &nibs, pack_neg, sign_rule, dst_ptr, block, prog_ctx, state, loc,
            );
        }
        FastDecimalStoreKind::UnsignedAsciiZoned { digits, .. } => {
            if state
                .decimal_policy
                .should_outline_codec_digits(digits.get())
            {
                let _ = emit_call_outlined_decimal_helper(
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
            if state
                .decimal_policy
                .should_outline_codec_digits(digits.get())
            {
                let _ = emit_call_outlined_decimal_helper(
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
                &nibs, pack_neg, sign, dialect, dst_ptr, block, prog_ctx, state, loc,
            );
        }
    }
}

/// Stores `(mag_store, pack_neg, signed_store)` into a hoisted loop `alloca` slot if `dst_place` is active in
/// `prog_ctx.hoisted_loop_decimals`, or packs directly into `dst_ptr` otherwise.
///
/// # Arguments
///
/// * `vals` - `(mag_store, pack_neg, signed_store)` tuple at `dst_kind.stored_width()`.
/// * `dst_place` - Destination [`HirPlace`].
/// * `dst_kind` - Destination [`FastDecimalStoreKind`].
/// * `dst_ptr` - Destination byte pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Forwards store triple, destination place/kind/ptr, and MLIR emission context."
)]
fn emit_store_or_hoist_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    vals: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_place: &HirPlace,
    dst_kind: FastDecimalStoreKind,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if dst_place.subscripts.is_empty()
        && let Some(hoisted) = prog_ctx
            .hoisted_loop_decimals
            .borrow()
            .get(&dst_place.item)
            .copied()
    {
        let raw = state.ctx.raw();
        let _ = block.append_operation(llvm::store(
            raw,
            vals.2,
            hoisted.val_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        let _ = block.append_operation(llvm::store(
            raw,
            vals.1,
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
        let _ = block.append_operation(llvm::store(
            raw,
            one,
            hoisted.dirty_slot,
            loc,
            llvm::LoadStoreOptions::new(),
        ));
        return;
    }
    emit_store_fast_decimal_value(vals, dst_kind, dst_ptr, block, prog_ctx, state, loc);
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
                let _ = loads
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
        let _ = stores.entry(plan.dst_place.item).or_insert((
            plan.dst_place,
            plan.dst_kind,
            plan.dst_scale,
        ));
    }
}

/// Emits inline MLIR for a [`FastDecimalArithPlan`] (including `ROUNDED`, `ON SIZE ERROR`, and basic-block SSA register caching).
///
/// # Arguments
///
/// * `plan` - Verified [`FastDecimalArithPlan`].
/// * `se_handlers` - `(on_size_error, not_on_size_error)` statement slices.
/// * `span` - Statement source span.
/// * `non_aliased` - Non-aliased scalar `DataItemId`s eligible for `bb_cache`.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand, destination, or `SIZE ERROR` handler lowering fails.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes arithmetic plan, SIZE ERROR slices, span, basic-block SSA cache, and MLIR context."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Handles unguarded stores, SIZE ERROR / TopDiv scf.if diamonds, and basic-block SSA caching."
)]
pub(crate) fn emit_fast_decimal_arith<'ctx, 'b, 'e: 'b>(
    plan: &FastDecimalArithPlan<'_>,
    se_handlers: (&[HirStmt], &[HirStmt]),
    span: SourceSpan,
    non_aliased: &BTreeSet<DataItemId>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let (on_se, not_se) = se_handlers;
    let has_se = !on_se.is_empty() || !not_se.is_empty();
    let is_top_div = matches!(plan.rhs, FastDecimalRhs::TopDiv { .. });
    let loc = state.loc(span)?;

    let (rounded_mag, true_neg, div_zero, proh_err, eval_w) =
        eval_and_round_plan_rhs(plan, bb_cache, block, prog_ctx, state, loc)?;
    let (mag_store, alg_neg, cap_ov, signed_store) = check_and_wrap_store_value(
        rounded_mag,
        true_neg,
        eval_w,
        plan.dst_kind,
        block,
        prog_ctx,
        state,
        loc,
    );
    let dst_view = lower_place_view(plan.dst_place, block, prog_ctx, state)?;
    let final_neg = emit_resolve_store_pack_neg(
        plan,
        (rounded_mag, true_neg, eval_w),
        alg_neg,
        dst_view.ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
    let store_w = plan.dst_kind.stored_width();
    let can_cache_dst = plan.dst_place.subscripts.is_empty()
        && non_aliased.contains(&plan.dst_place.item)
        && not_se.is_empty();

    if has_se || is_top_div {
        if has_se {
            bb_cache.clear();
        }
        let guard_cond = if has_se {
            let err1 = append_val(
                block,
                arith::ori(div_zero, proh_err, loc),
                prog_ctx.fallback_val,
            );
            append_val(block, arith::ori(err1, cap_ov, loc), prog_ctx.fallback_val)
        } else {
            div_zero
        };
        if can_cache_dst {
            let store_ty: Type<'ctx> =
                IntegerType::new(state.ctx.raw(), store_w.bit_width()).into();
            let then_reg = Region::new();
            let then_blk = then_reg.append_block(Block::new(&[]));
            if has_se {
                crate::lower_m13::emit_note_ec_size_error(
                    (div_zero, proh_err),
                    span,
                    &then_blk,
                    prog_ctx,
                    state,
                    loc,
                )?;
            }
            lower_stmt_slice(on_se, &then_blk, prog_ctx, state)?;
            let (lk, md) = plan.dst_kind.to_load_kind_and_digits();
            let load_e = FastDecimalExpr::Load {
                place: plan.dst_place,
                kind: lk,
                scale: plan.dst_scale,
                max_digits: md,
            };
            let untouched_v = eval_fast_decimal_expr(
                &load_e,
                store_w,
                &FastDecimalBlockCache::new(),
                &then_blk,
                prog_ctx,
                state,
                loc,
            )?;
            let _ = then_blk.append_operation(scf::r#yield(&[untouched_v], loc));

            let else_reg = Region::new();
            let else_blk = else_reg.append_block(Block::new(&[]));
            emit_store_or_hoist_fast_decimal_value(
                (mag_store, final_neg, signed_store),
                plan.dst_place,
                plan.dst_kind,
                dst_view.ptr,
                &else_blk,
                prog_ctx,
                state,
                loc,
            );
            let _ = else_blk.append_operation(scf::r#yield(&[signed_store], loc));
            let live_val = append_val(
                block,
                scf::r#if(guard_cond, &[store_ty], then_reg, else_reg, loc),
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
        } else {
            let then_reg = Region::new();
            let then_blk = then_reg.append_block(Block::new(&[]));
            if has_se {
                crate::lower_m13::emit_note_ec_size_error(
                    (div_zero, proh_err),
                    span,
                    &then_blk,
                    prog_ctx,
                    state,
                    loc,
                )?;
            }
            lower_stmt_slice(on_se, &then_blk, prog_ctx, state)?;
            let _ = then_blk.append_operation(scf::r#yield(&[], loc));

            let else_reg = Region::new();
            let else_blk = else_reg.append_block(Block::new(&[]));
            emit_store_or_hoist_fast_decimal_value(
                (mag_store, final_neg, signed_store),
                plan.dst_place,
                plan.dst_kind,
                dst_view.ptr,
                &else_blk,
                prog_ctx,
                state,
                loc,
            );
            lower_stmt_slice(not_se, &else_blk, prog_ctx, state)?;
            let _ = else_blk.append_operation(scf::r#yield(&[], loc));
            let _ = block.append_operation(scf::r#if(guard_cond, &[], then_reg, else_reg, loc));
            bb_cache.remove(plan.dst_place.item);
        }
        return Ok(());
    }

    emit_store_or_hoist_fast_decimal_value(
        (mag_store, final_neg, signed_store),
        plan.dst_place,
        plan.dst_kind,
        dst_view.ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
    if can_cache_dst {
        bb_cache.insert(
            plan.dst_place.item,
            CachedFastDecimal {
                signed_val: signed_store,
                width: store_w,
                scale: plan.dst_scale,
            },
        );
    } else {
        bb_cache.remove(plan.dst_place.item);
    }
    Ok(())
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
    let mut lv = eval_fast_decimal_expr(&plan.lhs, w, bb_cache, block, prog_ctx, state, loc)?;
    let mut rv = eval_fast_decimal_expr(&plan.rhs, w, bb_cache, block, prog_ctx, state, loc)?;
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
    Ok(append_val(
        block,
        arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
        prog_ctx.fallback_val,
    ))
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
    let call_op = OperationBuilder::new("cobol_dec.call", loc)
        .add_attributes(&[(
            Identifier::new(raw, "callee"),
            StringAttribute::new(raw, &sym).into(),
        )])
        .add_operands(args)
        .add_results(res_tys)
        .build()
        .unwrap_or(llvm::unreachable(loc));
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
            let _ = entry_blk.append_operation(func::r#return(&ret_vals, uloc));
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
    let _ = state.module.body().append_operation(fn_op);
}

/// Emits the body operations of a synthesized `@__cobol_dec_*` helper and returns its `func.return` operands.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `args` - `(arg0, arg1, arg2)` entry-block parameter SSA values.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone [`ProgramLowerCtx`] bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
#[expect(
    clippy::too_many_lines,
    reason = "Exhaustively synthesizes all 9 OutlinedDecimalHelperKey function bodies."
)]
fn emit_outlined_decimal_helper_body<'ctx, 'b>(
    key: OutlinedDecimalHelperKey,
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let width_for = |d: u8| {
        if d <= 18 {
            FastNumericWidth::Bits64
        } else {
            FastNumericWidth::Bits128
        }
    };
    match key {
        OutlinedDecimalHelperKey::UnpackPackedBcd {
            byte_len,
            digits,
            sign_rule,
        } => {
            let (res, _) = emit_unpack_comp3_to_int_inline(
                a0, byte_len, digits, sign_rule, block, helper_ctx, state, loc,
            );
            vec![res]
        }
        OutlinedDecimalHelperKey::PackPackedBcd { digits, sign_rule } => {
            let w = width_for(digits.get());
            let nibs =
                emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
            emit_pack_nibbles_to_comp3(&nibs, a1, sign_rule, a2, block, helper_ctx, state, loc);
            Vec::new()
        }
        OutlinedDecimalHelperKey::UnpackUnsignedAsciiZoned { byte_len } => {
            let (res, _) = emit_unpack_unsigned_zoned_ascii_inline(
                a0, byte_len, block, helper_ctx, state, loc,
            );
            vec![res]
        }
        OutlinedDecimalHelperKey::PackUnsignedAsciiZoned { digits } => {
            let w = width_for(digits.get());
            let nibs =
                emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
            emit_pack_nibbles_to_unsigned_zoned_ascii(&nibs, a1, block, helper_ctx, state, loc);
            Vec::new()
        }
        OutlinedDecimalHelperKey::UnpackZonedDisplay {
            digits,
            sign,
            dialect,
        } => {
            let (v, neg, _) = emit_unpack_zoned_display_inline(
                a0, digits, sign, dialect, block, helper_ctx, state, loc,
            );
            vec![v, neg]
        }
        OutlinedDecimalHelperKey::PackZonedDisplay {
            digits,
            sign,
            dialect,
        } => {
            let w = width_for(digits.get());
            let nibs =
                emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
            emit_pack_nibbles_to_zoned_display(
                &nibs, a1, sign, dialect, a2, block, helper_ctx, state, loc,
            );
            Vec::new()
        }
        OutlinedDecimalHelperKey::UdivRemPow10Rounded {
            width,
            exp,
            rounding,
        } => {
            let den = emit_pow10_const(exp, width, block, helper_ctx, state, loc);
            let (q_mag, r_mag) = if width == FastNumericWidth::Bits128 {
                emit_udiv_rem_u128_by_pow10(a0, exp, block, helper_ctx, state, loc)
            } else {
                emit_unsigned_div_rem_inline(a0, den, width, block, helper_ctx, state, loc)
            };
            let (rounded, proh) = emit_apply_iso_rounding(
                (q_mag, r_mag, den),
                a1,
                rounding,
                width,
                block,
                helper_ctx,
                state,
                loc,
            );
            vec![rounded, proh]
        }
        OutlinedDecimalHelperKey::UremPow10U128 { exp } => {
            let (_, rem) = emit_udiv_rem_u128_by_pow10(a0, exp, block, helper_ctx, state, loc);
            vec![rem]
        }
        OutlinedDecimalHelperKey::TopDivRemRounded { width, rounding } => {
            let (q_mag, r_mag) =
                emit_unsigned_div_rem_inline(a0, a1, width, block, helper_ctx, state, loc);
            let (rounded, proh) = emit_apply_iso_rounding(
                (q_mag, r_mag, a1),
                a2,
                rounding,
                width,
                block,
                helper_ctx,
                state,
                loc,
            );
            vec![rounded, proh]
        }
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

/// Emits branchless inline `i64`/`simd128` formatting for an eligible `1..=18`-digit [`FastNumericEditTemplate`].
///
/// # Arguments
///
/// * `src_val` - Signed `i64` unpacked source value.
/// * `scale_diff` - `i32::from(dst_scale) - i32::from(src_scale)`.
/// * `tpl` - Eligible [`FastNumericEditTemplate`] (`is_inline_simd_scatter_eligible(tpl) == true`).
/// * `dst_ptr` - Destination byte buffer pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
#[expect(
    clippy::too_many_arguments,
    reason = "Passes unpacked i64 source, scale delta, compiled template, destination pointer, and MLIR context."
)]
#[expect(
    clippy::too_many_lines,
    reason = "Single-pass branchless SSA synthesis covering all FastEditSlotOp instructions and floating currency/sign placement."
)]
pub(crate) fn emit_inline_fast_numeric_edited_move<'ctx, 'b, 'e: 'b>(
    src_val: Value<'ctx, 'b>,
    scale_diff: i32,
    tpl: &FastNumericEditTemplate,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i1_ty: Type<'ctx> = IntegerType::new(raw, 1).into();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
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
    let i8_c = |b: u8| -> Value<'ctx, 'b> {
        append_val(
            block,
            arith::constant(raw, IntegerAttribute::new(i8_ty, i64::from(b)).into(), loc),
            prog_ctx.fallback_val,
        )
    };

    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let raw_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, src_val, z64, loc),
        prog_ctx.fallback_val,
    );
    let neg_src = append_val(block, arith::subi(z64, src_val, loc), prog_ctx.fallback_val);
    let mag64 = append_val(
        block,
        arith::select(raw_neg, neg_src, src_val, loc),
        prog_ctx.fallback_val,
    );
    let fitted_mag = emit_rescale_and_fit_i64(
        mag64,
        scale_diff,
        tpl.digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let is_neg = if tpl.sign_capability == Signedness::Signed {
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
        tpl.digits.get(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let z8 = i8_c(0);
    let asc0 = i8_c(b'0');
    let space_c = i8_c(b' ');
    let plus_c = i8_c(b'+');
    let minus_c = i8_c(b'-');
    let fill_c = match tpl.suppress_fill {
        SuppressFillKind::Space => space_c,
        SuppressFillKind::Asterisk => i8_c(b'*'),
    };

    let mut out_bytes = Vec::with_capacity(usize::from(tpl.expected_byte_len));
    let mut float_positions: Vec<(usize, Value<'ctx, 'b>)> = Vec::new();
    let mut started = false_i1;
    let mut seen_sup_or_float = false;
    let mut in_float_prefix = false;
    let mut dig_idx = 0_usize;

    for &slot in &tpl.slots {
        match slot {
            FastEditSlotOp::ImpliedDecimal => {
                in_float_prefix = false;
                started = true_i1;
            }
            FastEditSlotOp::DigitSlot => {
                in_float_prefix = false;
                let nib = nibs.get(dig_idx).copied().unwrap_or(z8);
                dig_idx += 1;
                started = true_i1;
                out_bytes.push(append_val(
                    block,
                    arith::addi(nib, asc0, loc),
                    prog_ctx.fallback_val,
                ));
            }
            FastEditSlotOp::ZeroSuppress => {
                seen_sup_or_float = true;
                let nib = nibs.get(dig_idx).copied().unwrap_or(z8);
                dig_idx += 1;
                let d_nz = append_val(
                    block,
                    arith::cmpi(raw, CmpiPredicate::Ne, nib, z8, loc),
                    prog_ctx.fallback_val,
                );
                started = append_val(block, arith::ori(started, d_nz, loc), prog_ctx.fallback_val);
                let d_asc = append_val(block, arith::addi(nib, asc0, loc), prog_ctx.fallback_val);
                out_bytes.push(append_val(
                    block,
                    arith::select(started, d_asc, fill_c, loc),
                    prog_ctx.fallback_val,
                ));
            }
            FastEditSlotOp::FloatAnchor => {
                seen_sup_or_float = true;
                in_float_prefix = true;
                float_positions.push((out_bytes.len(), false_i1));
                out_bytes.push(space_c);
            }
            FastEditSlotOp::FloatDigit => {
                seen_sup_or_float = true;
                let nib = nibs.get(dig_idx).copied().unwrap_or(z8);
                dig_idx += 1;
                let d_nz = append_val(
                    block,
                    arith::cmpi(raw, CmpiPredicate::Ne, nib, z8, loc),
                    prog_ctx.fallback_val,
                );
                started = append_val(block, arith::ori(started, d_nz, loc), prog_ctx.fallback_val);
                let d_asc = append_val(block, arith::addi(nib, asc0, loc), prog_ctx.fallback_val);
                float_positions.push((out_bytes.len(), started));
                out_bytes.push(append_val(
                    block,
                    arith::select(started, d_asc, space_c, loc),
                    prog_ctx.fallback_val,
                ));
            }
            FastEditSlotOp::DecimalPoint => {
                in_float_prefix = false;
                started = true_i1;
                out_bytes.push(i8_c(tpl.decimal_char));
            }
            FastEditSlotOp::GroupSep
            | FastEditSlotOp::InsertBlank
            | FastEditSlotOp::InsertZero
            | FastEditSlotOp::InsertSlash => {
                let lit_b = match slot {
                    FastEditSlotOp::GroupSep => tpl.group_sep_char,
                    FastEditSlotOp::InsertBlank => b' ',
                    FastEditSlotOp::InsertZero => b'0',
                    _ => b'/',
                };
                let lit_c = i8_c(lit_b);
                if seen_sup_or_float {
                    if in_float_prefix {
                        float_positions.push((out_bytes.len(), started));
                    }
                    out_bytes.push(append_val(
                        block,
                        arith::select(started, lit_c, fill_c, loc),
                        prog_ctx.fallback_val,
                    ));
                } else {
                    out_bytes.push(lit_c);
                }
            }
            FastEditSlotOp::FixedSignPlus => {
                out_bytes.push(append_val(
                    block,
                    arith::select(is_neg, minus_c, plus_c, loc),
                    prog_ctx.fallback_val,
                ));
            }
            FastEditSlotOp::FixedSignMinus => {
                out_bytes.push(append_val(
                    block,
                    arith::select(is_neg, minus_c, space_c, loc),
                    prog_ctx.fallback_val,
                ));
            }
            FastEditSlotOp::FixedCreditCr | FastEditSlotOp::FixedDebitDb => {
                let (c0, c1) = if slot == FastEditSlotOp::FixedCreditCr {
                    (i8_c(b'C'), i8_c(b'R'))
                } else {
                    (i8_c(b'D'), i8_c(b'B'))
                };
                out_bytes.push(append_val(
                    block,
                    arith::select(is_neg, c0, space_c, loc),
                    prog_ctx.fallback_val,
                ));
                out_bytes.push(append_val(
                    block,
                    arith::select(is_neg, c1, space_c, loc),
                    prog_ctx.fallback_val,
                ));
            }
            FastEditSlotOp::FixedCurrencyByte(b) => {
                out_bytes.push(i8_c(b));
            }
        }
    }

    let float_byte_opt = match tpl.float_sym {
        FastFloatSymbol::None => None,
        FastFloatSymbol::SignPlusOrMinus => Some(append_val(
            block,
            arith::select(is_neg, minus_c, plus_c, loc),
            prog_ctx.fallback_val,
        )),
        FastFloatSymbol::SignMinusOrSpace => Some(append_val(
            block,
            arith::select(is_neg, minus_c, space_c, loc),
            prog_ctx.fallback_val,
        )),
        FastFloatSymbol::AsciiCurrency(b) => Some(i8_c(b)),
    };
    if let Some(float_b) = float_byte_opt {
        for (idx, &(out_pos, cur_started)) in float_positions.iter().enumerate() {
            let next_started = float_positions.get(idx + 1).map_or(true_i1, |&(_, ns)| ns);
            let not_cur = append_val(
                block,
                arith::xori(cur_started, true_i1, loc),
                prog_ctx.fallback_val,
            );
            let place_here = append_val(
                block,
                arith::andi(not_cur, next_started, loc),
                prog_ctx.fallback_val,
            );
            for slot_ref in out_bytes.iter_mut().skip(out_pos).take(1) {
                *slot_ref = append_val(
                    block,
                    arith::select(place_here, float_b, *slot_ref, loc),
                    prog_ctx.fallback_val,
                );
            }
        }
    }

    emit_store_bytes_simd(&out_bytes, dst_ptr, block, prog_ctx, state, loc);
}
