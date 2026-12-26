//! Cohesive `policy_and_plan` submodule for `fast_decimal`.

use super::{
    AddSubKind, CachedFastDecimal, FastDecimalArithPlan, FastDecimalBlockCache, FastDecimalCmpPlan,
    FastDecimalExpr, FastDecimalLoadKind, FastDecimalLoweringPolicy, FastDecimalRhs,
    FastDecimalStoreKind, FastNumericWidth, PackedSignRule, ScaleAlignPlan, ZonedZeroSignPolicy,
};
use crate::lower_from_hir::{ModuleLowerState, ProgramLowerCtx, append_val, emit_i64};
use crate::opt_fastpath::ModuloSemantics;
use coblang_common::{
    DataItemId, DecimalOutlineDigitThreshold, LevelNumber, OptimizationLevel, PackedByteLen,
};
use coblang_decimal::{OverpunchDialect, Uint256};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, HirBinOp, HirConstValue, HirDecimalSign, HirExpr,
    HirFigurative, HirInternalCharset, HirM12Arg, HirM12Callee, HirM12FunctionCall,
    HirParamLengthMode, HirPlace, HirProgram, HirProgramFormatting, HirRounding, HirSignConvention,
    HirStorageSection, HirType, NumericSignSpec, Signedness,
};
use coblang_intrinsics::IntrinsicId;
use melior::dialect::arith;
use melior::dialect::arith::CmpiPredicate;
use melior::ir::attribute::IntegerAttribute;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};
use std::collections::{BTreeMap, BTreeSet};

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

impl PackedSignRule {
    /// Returns `true` when `self` retains negative signs (`SignedStandard`).
    #[must_use]
    pub const fn is_signed(self) -> bool {
        matches!(self, Self::SignedStandard)
    }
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
pub(super) fn is_dynamic_len_item(item: DataItemId, prog: &HirProgram) -> bool {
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
pub(super) const fn count_digits_u128(mut mag: u128) -> u8 {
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
pub(super) fn classify_fast_decimal_mod_rem<'a>(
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
pub(super) fn is_gnu_raw_zoned_zero_or_pair_cmp(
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
pub(super) fn emit_pow10_const<'ctx, 'b, 'e: 'b>(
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
pub(super) fn coerce_signed_width<'ctx, 'b, 'e: 'b>(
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
pub(super) fn emit_apply_packed_sign_nibble<'ctx, 'b, 'e: 'b>(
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
