//! Cohesive `value_encoder` submodule for `storage_init`.

use super::slab_planner::encode_target_index_bytes;
use super::{
    SubscriptedInitPlan, adjust_host_encoded_native_scalar, is_item_under_redefines,
    make_runtime_field_spec, resolved_item_elem_byte_size,
};
use coblang_common::{DataItemId, LevelNumber, Result};
use coblang_decimal::{FixedDecimal, OverpunchDialect};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    HirConstValue, HirDataItem, HirDecimalSign, HirInitFiller, HirInitValueMode, HirOccursDim,
    HirPlace, HirProgram, HirSignConvention, HirSortTableSpec, HirType,
};
use coblang_pic::{
    DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc, MoveSource,
    encode_zoned_negative_zero, execute_move,
};
use coblang_rt_core::desc_codec::{
    DecodedInitPlan, DecodedTableSortPlan, FillerMembership, RedefinesMembership, RuntimeInitEntry,
    RuntimeTableSortKey, encode_init_plan, encode_table_sort_plan,
};
use std::collections::BTreeSet;

/// Encodes an [`HirConstValue`] into `slice` according to `desc` in the compiler host's byte order.
///
/// # Arguments
///
/// * `val` - Constant `VALUE` payload.
/// * `slice` - Mutable target element bytes.
/// * `desc` - Field descriptor.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if decimal literal parsing or target encoding fails.
pub fn encode_const_into_slice(
    val: &HirConstValue,
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) -> Result<()> {
    encode_const_into_slice_for_endian(
        val,
        slice,
        desc,
        coblang_common::TargetEndianness::default(),
        interner,
    )
}

/// Encodes an [`HirConstValue`] into `slice` according to `desc` and `target_endianness` (preserving `VALUE -0` on signed `ZonedDecimal`!).
///
/// # Arguments
///
/// * `val` - Constant `VALUE` payload.
/// * `slice` - Mutable target element bytes.
/// * `desc` - Field descriptor.
/// * `target_endianness` - Target CPU native byte order.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if decimal literal parsing or target encoding fails.
pub(super) fn encode_const_into_slice_for_endian(
    val: &HirConstValue,
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    target_endianness: coblang_common::TargetEndianness,
    interner: &SymbolInterner,
) -> Result<()> {
    match val {
        HirConstValue::Bytes(bytes) => {
            if matches!(
                desc.ty,
                HirType::AlphanumericEdited { .. } | HirType::NumericEdited { .. }
            ) {
                copy_raw_space_padded(bytes, slice, desc.overpunch.space_byte());
                return Ok(());
            }
            execute_move(MoveSource::AlphanumericLiteral(bytes), slice, desc).map(|()| {
                adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
            })
        }
        HirConstValue::NationalBytes(be_bytes) => {
            let le_bytes = coblang_rt_core::field_ops::swap_utf16be_to_le(be_bytes);
            execute_move(MoveSource::NationalLiteralUtf16Le(&le_bytes), slice, desc)
        }
        HirConstValue::Utf8Bytes(u8_bytes) => {
            execute_move(MoveSource::Utf8Literal(u8_bytes), slice, desc)
        }
        HirConstValue::Figurative(fig) => {
            execute_move(MoveSource::Figurative(fig.clone()), slice, desc).map(|()| {
                adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
            })
        }
        HirConstValue::Decimal { text, scale, sign } => {
            let raw_txt = interner.resolve_original(*text).unwrap_or("0").trim();
            let stripped = raw_txt.trim_start_matches(['+', '-']);
            let is_explicit_neg = *sign == HirDecimalSign::Negative || raw_txt.starts_with('-');
            let is_all_zero = !stripped.is_empty() && stripped.bytes().all(|b| b == b'0');
            if is_all_zero && is_explicit_neg && matches!(desc.ty, HirType::ZonedDecimal { .. }) {
                encode_zoned_negative_zero(slice, desc);
                return Ok(());
            }
            let ascii = format_hir_decimal_ascii(raw_txt, *scale, *sign);
            if matches!(
                desc.ty,
                HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
            ) {
                return coblang_pic::move_engine::encode_ascii_into_float_field(
                    &ascii, slice, &desc.ty,
                )
                .map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                });
            }
            if desc.ty == HirType::Index {
                let iv = ascii.parse::<i64>().unwrap_or(1);
                encode_target_index_bytes(iv, slice, target_endianness);
                return Ok(());
            }
            FixedDecimal::parse_str(&ascii).and_then(|parsed_dec| {
                execute_move(MoveSource::Decimal(parsed_dec), slice, desc).map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                })
            })
        }
        HirConstValue::Float(sym) => {
            let f_txt = interner.resolve_original(*sym).unwrap_or("0").trim();
            if matches!(
                desc.ty,
                HirType::FloatBinary { .. } | HirType::FloatDecimal { .. }
            ) {
                return coblang_pic::move_engine::encode_ascii_into_float_field(
                    f_txt, slice, &desc.ty,
                )
                .map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                });
            }
            parse_scientific_or_decimal(f_txt).and_then(|parsed_dec| {
                execute_move(MoveSource::Decimal(parsed_dec), slice, desc).map(|()| {
                    adjust_host_encoded_native_scalar(slice, &desc.ty, target_endianness);
                })
            })
        }
    }
}

/// Parses an ordinary or scientific (`1.25E+02`) literal string into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `text` - Floating-point or decimal literal string.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::DecimalDomain`] if `text` is invalid.
pub fn parse_scientific_or_decimal(text: &str) -> Result<FixedDecimal> {
    let norm = text.trim().replace(',', ".");
    if let Some(e_pos) = norm.find(['e', 'E']) {
        let (mant_str, exp_part) = norm.split_at(e_pos);
        let exp_str = exp_part.get(1..).unwrap_or("0");
        let exp_val: i16 = exp_str.parse().unwrap_or(0);
        let base = FixedDecimal::parse_str(mant_str)?;
        let new_sc = base.scale().saturating_sub(exp_val).clamp(-76, 76);
        FixedDecimal::try_new(base.mantissa(), new_sc)
    } else {
        FixedDecimal::parse_str(&norm)
    }
}

/// Formats `(raw_text, scale, sign)` from [`HirConstValue::Decimal`] into a canonical ASCII decimal string.
///
/// # Arguments
///
/// * `raw_text` - Interned digit string (may carry leading `+` or `-` for `IntegerLit`).
/// * `scale` - Scale factor (`> 0` fractional digits, `< 0` trailing `P` zeros).
/// * `sign` - Explicit decimal sign qualifier.
#[must_use]
pub fn format_hir_decimal_ascii(
    raw_text: &str,
    scale: coblang_common::ScaleFactor,
    sign: HirDecimalSign,
) -> String {
    let trimmed = raw_text.trim();
    let is_neg = sign == HirDecimalSign::Negative || trimmed.starts_with('-');
    let digits = trimmed.trim_start_matches(['+', '-']);
    let clean_digits = if digits.is_empty() { "0" } else { digits };
    let prefix = if is_neg { "-" } else { "" };
    let sc = scale.get();
    if sc <= 0 {
        let zeros = usize::try_from(-sc).unwrap_or(0);
        let mut out = String::with_capacity(prefix.len() + clean_digits.len() + zeros);
        out.push_str(prefix);
        out.push_str(clean_digits);
        for _ in 0..zeros {
            out.push('0');
        }
        out
    } else {
        let frac = usize::try_from(sc).unwrap_or(0);
        if frac >= clean_digits.len() {
            let pad = frac - clean_digits.len();
            let mut out = String::with_capacity(prefix.len() + 2 + frac);
            out.push_str(prefix);
            out.push_str("0.");
            for _ in 0..pad {
                out.push('0');
            }
            out.push_str(clean_digits);
            out
        } else {
            let split = clean_digits.len() - frac;
            let (int_p, frac_p) = clean_digits.split_at(split);
            format!("{prefix}{int_p}.{frac_p}")
        }
    }
}

/// Builds a serialized [`DecodedInitPlan`] byte vector for `target` inside `prog`.
///
/// # Arguments
///
/// * `target` - Resolved target [`HirPlace`].
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if pre-encoding an item's `VALUE` fails.
pub fn build_serialized_init_plan(
    target: &HirPlace,
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let zero_outer = vec![0_usize; target.subscripts.len()];
    build_serialized_init_plan_for_outer(target, &zero_outer, filler, value_mode, prog, interner)
}

/// Enumerates [`SubscriptedInitPlan`] entries when a subscripted `INITIALIZE ... TO VALUE` target contains multi-`VALUES` table items.
///
/// # Arguments
///
/// * `target` - Resolved subscripted target [`HirPlace`].
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if pre-encoding an item's `VALUE` fails.
pub fn enumerate_subscripted_init_plans(
    target: &HirPlace,
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Option<Vec<SubscriptedInitPlan>>> {
    if target.subscripts.is_empty()
        || target.refmod.is_some()
        || value_mode == HirInitValueMode::DefaultCategory
        || !subtree_has_table_values(target.item, prog)
    {
        return Ok(None);
    }
    let Some(base_item) = prog.data_items.get(target.item.as_u32() as usize) else {
        return Ok(None);
    };
    let outer_dims = base_item
        .dimensions
        .get(..target.subscripts.len())
        .unwrap_or(&[]);
    if outer_dims.is_empty() {
        return Ok(None);
    }
    let mut coords_list = Vec::new();
    let mut scratch = Vec::with_capacity(outer_dims.len());
    collect_dim_coords(outer_dims, 0, &mut scratch, &mut coords_list);
    coords_list
        .into_iter()
        .map(|(rel_off, coords)| {
            build_serialized_init_plan_for_outer(
                target, &coords, filler, value_mode, prog, interner,
            )
            .map(|plan_bytes| SubscriptedInitPlan {
                rel_offset: rel_off,
                plan_bytes,
            })
        })
        .collect::<Result<Vec<_>>>()
        .map(|out| (!out.is_empty()).then_some(out))
}

/// Returns `true` if `item_id` or any descendant of `item_id` has an entry in `prog.table_init_values`.
///
/// # Arguments
///
/// * `item_id` - Root or target [`DataItemId`].
/// * `prog` - Enclosing [`HirProgram`].
pub(super) fn subtree_has_table_values(item_id: DataItemId, prog: &HirProgram) -> bool {
    if prog.table_init_values.contains_key(&item_id) {
        return true;
    }
    let start_idx = (item_id.as_u32() as usize).saturating_add(1);
    for cand in prog.data_items.get(start_idx..).unwrap_or(&[]) {
        if matches!(
            cand.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) {
            continue;
        }
        if !is_descendant_of(cand, item_id, &prog.data_items) {
            break;
        }
        if prog.table_init_values.contains_key(&cand.id) {
            return true;
        }
    }
    false
}

/// Resolves `(FillerPolicy, InitCategoryMask, DefaultInitMode)` for an `INITIALIZE` plan.
///
/// # Arguments
///
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `default_byte` - Optional program-wide default unvalued storage byte.
pub(super) fn resolve_init_plan_policies(
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    default_byte: Option<u8>,
) -> (FillerPolicy, InitCategoryMask, DefaultInitMode) {
    let filler_policy = match filler {
        HirInitFiller::ExcludeFiller => FillerPolicy::SkipFiller,
        HirInitFiller::IncludeFiller => FillerPolicy::IncludeFiller,
    };
    let to_value_mask = match value_mode {
        HirInitValueMode::DefaultCategory => InitCategoryMask::NONE,
        HirInitValueMode::RestoreValue | HirInitValueMode::RestoreValueThenDefault => {
            InitCategoryMask::ALL
        }
        HirInitValueMode::RestoreCategory(cat) => InitCategoryMask::from_category(cat),
    };
    let eff_default_mode = match value_mode {
        HirInitValueMode::RestoreValue | HirInitValueMode::RestoreCategory(_) => {
            DefaultInitMode::ValueOnlySkipUnvalued
        }
        HirInitValueMode::DefaultCategory | HirInitValueMode::RestoreValueThenDefault => {
            default_byte.map_or(
                DefaultInitMode::StandardCobol,
                DefaultInitMode::DefaultByteForNonData,
            )
        }
    };
    (filler_policy, to_value_mask, eff_default_mode)
}

/// Builds a single-entry serialized `DecodedInitPlan` for a reference-modified `INITIALIZE` target.
///
/// # Arguments
///
/// * `target` - Reference-modified target `HirPlace`.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `to_value_mask` - Category mask eligible for `VALUE` restoration.
/// * `eff_default_mode` - Effective `DefaultInitMode` when `VALUE` bytes exist.
/// * `prog` - Enclosing `HirProgram`.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Propagates `CoblangError` if initial `VALUE` literal encoding fails.
pub(super) fn build_refmod_serialized_init_plan(
    target: &HirPlace,
    value_mode: HirInitValueMode,
    to_value_mask: InitCategoryMask,
    eff_default_mode: DefaultInitMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let base_item_opt = prog.data_items.get(target.item.as_u32() as usize);
    let mut spec = make_runtime_field_spec(target.effective_ty.clone(), prog.formatting);
    let vb_res: Result<(u32, Option<Vec<u8>>)> = if value_mode != HirInitValueMode::DefaultCategory
        && let Some(b_item) = base_item_opt
        && let Some(gv) = &b_item.initial_value
    {
        let has_unb = prog
            .data_items
            .get((b_item.id.as_u32() as usize)..)
            .unwrap_or(&[])
            .iter()
            .take_while(|cand| {
                cand.id == b_item.id || is_descendant_of(cand, b_item.id, &prog.data_items)
            })
            .any(|cand| cand.dimensions.iter().any(|d| d.max == u32::MAX));
        let c_len = if has_unb {
            65_536
        } else {
            b_item.total_byte_size.clamp(1, 65_536)
        };
        let mut g_buf = vec![spec.desc.overpunch.space_byte(); c_len as usize];
        spec.desc.ty = HirType::Group {
            static_byte_len: c_len,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        };
        encode_const_for_program(gv, &mut g_buf, &spec.desc, prog, interner)
            .map(|()| (c_len, Some(g_buf)))
    } else {
        Ok((target.effective_ty.static_byte_size().max(1), None))
    };
    vb_res.map(|(cap_len, vb)| {
        let has_vb = vb.is_some();
        let entry = RuntimeInitEntry {
            offset: 0,
            dims: Vec::new(),
            byte_len: cap_len,
            desc: spec.desc,
            filler: FillerMembership::NamedField,
            redefines: RedefinesMembership::PrimaryStorage,
            value_bytes: vb,
        };
        encode_init_plan(&DecodedInitPlan {
            filler_policy: FillerPolicy::IncludeFiller,
            to_value_mask,
            default_mode: if has_vb {
                eff_default_mode
            } else {
                prog.formatting.default_byte.map_or(
                    DefaultInitMode::StandardCobol,
                    DefaultInitMode::DefaultByteForNonData,
                )
            },
            entries: vec![entry],
        })
    })
}

/// Builds a single-entry serialized `DecodedInitPlan` for a dynamic-ODO `Group` item bearing a group `VALUE`.
///
/// # Arguments
///
/// * `b_item` - Target dynamic-ODO `HirDataItem`.
/// * `gv` - Group-level initial `HirConstValue`.
/// * `filler_policy` - Resolved `FillerPolicy`.
/// * `to_value_mask` - Category mask eligible for `VALUE` restoration.
/// * `eff_default_mode` - Effective `DefaultInitMode`.
/// * `prog` - Enclosing `HirProgram`.
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Propagates `CoblangError` if encoding `gv` fails.
pub(super) fn build_dynamic_odo_group_init_plan(
    b_item: &HirDataItem,
    gv: &HirConstValue,
    filler_policy: FillerPolicy,
    to_value_mask: InitCategoryMask,
    eff_default_mode: DefaultInitMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let has_unb = prog
        .data_items
        .get((b_item.id.as_u32() as usize)..)
        .unwrap_or(&[])
        .iter()
        .take_while(|cand| {
            cand.id == b_item.id || is_descendant_of(cand, b_item.id, &prog.data_items)
        })
        .any(|cand| cand.dimensions.iter().any(|d| d.max == u32::MAX));
    let cap_len = if has_unb {
        65_536
    } else {
        b_item.total_byte_size.clamp(1, 65_536)
    };
    let mut spec = make_runtime_field_spec(
        HirType::Group {
            static_byte_len: cap_len,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        },
        prog.formatting,
    );
    let mut g_buf = vec![spec.desc.overpunch.space_byte(); cap_len as usize];
    encode_const_for_program(gv, &mut g_buf, &spec.desc, prog, interner).map(|()| {
        spec.desc.ty = HirType::Group {
            static_byte_len: cap_len,
            odo_presence: coblang_hir::DynamicOdoPresence::StaticSize,
        };
        encode_init_plan(&DecodedInitPlan {
            filler_policy,
            to_value_mask,
            default_mode: eff_default_mode,
            entries: vec![RuntimeInitEntry {
                offset: 0,
                dims: Vec::new(),
                byte_len: cap_len,
                desc: spec.desc,
                filler: FillerMembership::NamedField,
                redefines: RedefinesMembership::PrimaryStorage,
                value_bytes: Some(g_buf),
            }],
        })
    })
}

/// Builds a serialized [`DecodedInitPlan`] for `target` at outer subscript coordinates `outer_coords`.
///
/// # Arguments
///
/// * `target` - Resolved target [`HirPlace`].
/// * `outer_coords` - Zero-based outer subscript coordinates (`len == target.subscripts.len()`).
/// * `filler` - `WITH FILLER` inclusion policy.
/// * `value_mode` - `TO VALUE` restoration policy.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner for literal text decoding.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if initial `VALUE` literal encoding fails.
pub(super) fn build_serialized_init_plan_for_outer(
    target: &HirPlace,
    outer_coords: &[usize],
    filler: HirInitFiller,
    value_mode: HirInitValueMode,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<Vec<u8>> {
    let (filler_policy, to_value_mask, eff_default_mode) =
        resolve_init_plan_policies(filler, value_mode, prog.formatting.default_byte);

    if target.refmod.is_some() {
        return build_refmod_serialized_init_plan(
            target,
            value_mode,
            to_value_mask,
            eff_default_mode,
            prog,
            interner,
        );
    }

    let base_item_opt = prog.data_items.get(target.item.as_u32() as usize);
    if value_mode != HirInitValueMode::DefaultCategory
        && let Some(b_item) = base_item_opt
        && matches!(
            b_item.ty,
            HirType::Group {
                odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
        && let Some(gv) = &b_item.initial_value
    {
        return build_dynamic_odo_group_init_plan(
            b_item,
            gv,
            filler_policy,
            to_value_mask,
            eff_default_mode,
            prog,
            interner,
        );
    }

    let mut entries = Vec::new();
    let idx = target.item.as_u32() as usize;
    prog.data_items
        .get(idx..=idx)
        .unwrap_or(&[])
        .iter()
        .try_for_each(|base_item| {
            collect_item_or_group_init_entries(
                base_item,
                outer_coords,
                prog,
                interner,
                &mut entries,
            )
        })
        .map(|()| {
            encode_init_plan(&DecodedInitPlan {
                filler_policy,
                to_value_mask,
                default_mode: eff_default_mode,
                entries,
            })
        })
}

/// Enumerates `(byte_offset, zero_based_coords)` across `dims` in row-major order.
///
/// # Arguments
///
/// * `dims` - Slice of [`HirOccursDim`] dimensions.
/// * `acc_off` - Accumulated byte offset so far.
/// * `cur_coords` - Working coordinate stack.
/// * `out` - Output vector of `(byte_offset, coords)` pairs.
pub(super) fn collect_dim_coords(
    dims: &[HirOccursDim],
    acc_off: u32,
    cur_coords: &mut Vec<usize>,
    out: &mut Vec<(u32, Vec<usize>)>,
) {
    if let Some((first, rest)) = dims.split_first() {
        let count = first.max.clamp(1, 65_536) as usize;
        for idx in 0..count {
            cur_coords.push(idx);
            let step = u32::try_from(idx)
                .unwrap_or(0)
                .saturating_mul(first.element_byte_stride);
            collect_dim_coords(rest, acc_off.saturating_add(step), cur_coords, out);
            let _ignored = cur_coords.pop();
        }
    } else {
        out.push((acc_off, cur_coords.clone()));
    }
}

/// Computes the row-major flat index across `all_dims` from `outer_coords` followed by `inner_coords`.
///
/// # Arguments
///
/// * `all_dims` - Complete outer-to-inner dimension slice of the item.
/// * `outer_coords` - Outer subscript coordinates.
/// * `inner_coords` - Inner occurrence coordinates.
pub(super) fn row_major_flat_index(
    all_dims: &[HirOccursDim],
    outer_coords: &[usize],
    inner_coords: &[usize],
) -> usize {
    let mut flat = 0_usize;
    for (dim_idx, dim) in all_dims.iter().enumerate() {
        let coord = if let Some(&c) = outer_coords.get(dim_idx) {
            c
        } else {
            inner_coords
                .get(dim_idx.saturating_sub(outer_coords.len()))
                .copied()
                .unwrap_or(0)
        };
        let extent = dim.max.max(1) as usize;
        flat = flat.saturating_mul(extent).saturating_add(coord);
    }
    flat
}

/// Appends [`RuntimeInitEntry`] records for `base_item` (either a `Group`'s elementary descendants or a single elementary item).
///
/// # Arguments
///
/// * `base_item` - Target root or `INITIALIZE` item.
/// * `outer_coords` - Zero-based outer subscript coordinates (`empty` when unsubscripted).
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `entries` - Output entry accumulator.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `VALUE` encoding fails for `base_item` or its descendants.
pub(super) fn collect_item_or_group_init_entries(
    base_item: &HirDataItem,
    outer_coords: &[usize],
    prog: &HirProgram,
    interner: &SymbolInterner,
    entries: &mut Vec<RuntimeInitEntry>,
) -> Result<()> {
    if matches!(base_item.ty, HirType::Group { .. }) {
        return collect_group_init_entries(base_item, outer_coords, prog, interner, entries);
    }
    append_elementary_init_entries(
        base_item,
        0,
        outer_coords,
        (
            FillerMembership::NamedField,
            RedefinesMembership::PrimaryStorage,
        ),
        prog,
        interner,
        entries,
    )
}

/// Collects [`RuntimeInitEntry`] records for all elementary descendants of `group_item`.
///
/// # Arguments
///
/// * `group_item` - Target group [`HirDataItem`].
/// * `outer_coords` - Zero-based outer subscript coordinates (`empty` when unsubscripted).
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `entries` - Output entry accumulator.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `VALUE` encoding fails for any subordinate item.
pub(super) fn collect_group_init_entries(
    group_item: &HirDataItem,
    outer_coords: &[usize],
    prog: &HirProgram,
    interner: &SymbolInterner,
    entries: &mut Vec<RuntimeInitEntry>,
) -> Result<()> {
    let base_dim_depth = outer_coords.len();
    let start_idx = (group_item.id.as_u32() as usize).saturating_add(1);
    let tail = prog.data_items.get(start_idx..).unwrap_or(&[]);
    let mut odo_objects = BTreeSet::new();
    for cand in tail {
        if matches!(
            cand.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) {
            continue;
        }
        if !is_descendant_of(cand, group_item.id, &prog.data_items) {
            break;
        }
        for dim in cand.dimensions.get(base_dim_depth..).unwrap_or(&[]) {
            if let Some(odo_id) = dim.depending_on {
                let _ignored = odo_objects.insert(odo_id);
            }
        }
    }
    tail.iter()
        .filter(|cand| {
            !matches!(
                cand.level,
                LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
            )
        })
        .take_while(|cand| is_descendant_of(cand, group_item.id, &prog.data_items))
        .filter(|cand| !matches!(cand.ty, HirType::Group { .. }))
        .try_for_each(|cand| {
            let rel_off = cand
                .byte_offset
                .as_u32()
                .saturating_sub(group_item.byte_offset.as_u32());
            let filler = if cand.name.is_none() {
                FillerMembership::FillerField
            } else {
                FillerMembership::NamedField
            };
            let redefines = if odo_objects.contains(&cand.id)
                || is_item_under_redefines(cand, Some(group_item.id), &prog.data_items)
            {
                RedefinesMembership::RedefinesAlias
            } else {
                RedefinesMembership::PrimaryStorage
            };
            append_elementary_init_entries(
                cand,
                rel_off,
                outer_coords,
                (filler, redefines),
                prog,
                interner,
                entries,
            )
        })
}

/// Appends one or more [`RuntimeInitEntry`] records for an elementary item (expanding per-occurrence `VALUES` lists when present).
///
/// # Arguments
///
/// * `cand` - Elementary [`HirDataItem`].
/// * `rel_off` - Relative byte offset of element `(1, ...)` from the target base.
/// * `outer_coords` - Zero-based outer subscript coordinates already applied on the target.
/// * `membership` - `(FillerMembership, RedefinesMembership)` classification pair.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
/// * `entries` - Output entry accumulator.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if initial `VALUE` literal encoding fails.
pub(super) fn append_elementary_init_entries(
    cand: &HirDataItem,
    rel_off: u32,
    outer_coords: &[usize],
    membership: (FillerMembership, RedefinesMembership),
    prog: &HirProgram,
    interner: &SymbolInterner,
    entries: &mut Vec<RuntimeInitEntry>,
) -> Result<()> {
    let (filler, redefines) = membership;
    let elem_len = resolved_item_elem_byte_size(cand);
    let desc = make_runtime_field_spec(cand.ty.clone(), prog.formatting).desc;
    let inner_dims = cand.dimensions.get(outer_coords.len()..).unwrap_or(&[]);
    if let Some(multi) = prog.table_init_values.get(&cand.id) {
        let mut coords_list = Vec::new();
        let mut scratch = Vec::with_capacity(inner_dims.len());
        collect_dim_coords(inner_dims, 0, &mut scratch, &mut coords_list);
        return coords_list
            .into_iter()
            .try_for_each(|(inner_off, inner_coords)| {
                let flat_idx = row_major_flat_index(&cand.dimensions, outer_coords, &inner_coords);
                let vb_res = multi.get(flat_idx).map_or(Ok(None), |v| {
                    let mut buf = vec![0_u8; elem_len as usize];
                    encode_const_for_program(v, &mut buf, &desc, prog, interner).map(|()| Some(buf))
                });
                vb_res.map(|vb| {
                    entries.push(RuntimeInitEntry {
                        offset: rel_off.saturating_add(inner_off),
                        dims: Vec::new(),
                        byte_len: elem_len,
                        desc: desc.clone(),
                        filler,
                        redefines,
                        value_bytes: vb,
                    });
                })
            });
    }
    encode_effective_init_value(cand, prog, elem_len as usize, &desc, interner).map(|vb| {
        let dims = inner_dims
            .iter()
            .map(|d| (d.max.max(1), d.element_byte_stride))
            .collect();
        entries.push(RuntimeInitEntry {
            offset: rel_off,
            dims,
            byte_len: elem_len,
            desc,
            filler,
            redefines,
            value_bytes: vb,
        });
    })
}

/// Returns `true` if `cand` has `ancestor_id` in its `parent` chain.
///
/// # Arguments
///
/// * `cand` - Candidate child item.
/// * `ancestor_id` - Target ancestor group ID.
/// * `all_items` - Program data items slice.
pub(super) fn is_descendant_of(
    cand: &HirDataItem,
    ancestor_id: DataItemId,
    all_items: &[HirDataItem],
) -> bool {
    let mut cur = cand.parent;
    for _ in 0..all_items.len() {
        if cur == Some(ancestor_id) {
            return true;
        }
        let Some(p_item) = cur.and_then(|pid| all_items.get(pid.as_u32() as usize)) else {
            break;
        };
        cur = p_item.parent;
    }
    false
}

/// Pre-encodes an item's declared `VALUE` (or an enclosing group's `VALUE`) for `INITIALIZE ... TO VALUE`.
///
/// # Arguments
///
/// * `item` - Elementary item.
/// * `prog` - Enclosing [`HirProgram`] (for inherited group `VALUE`, dialect formatting, and collation).
/// * `elem_len` - Elementary byte length.
/// * `desc` - Field descriptor.
/// * `interner` - Symbol interner for literal text resolution.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if item or inherited group `VALUE` encoding fails.
pub(super) fn encode_effective_init_value(
    item: &HirDataItem,
    prog: &HirProgram,
    elem_len: usize,
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) -> Result<Option<Vec<u8>>> {
    let all_items = &prog.data_items;
    if let Some(v) = &item.initial_value {
        let mut buf = vec![0_u8; elem_len];
        return encode_const_for_program(v, &mut buf, desc, prog, interner).map(|()| Some(buf));
    }
    let mut cur_p = item.parent;
    for _ in 0..all_items.len() {
        let Some(p_item) = cur_p.and_then(|pid| all_items.get(pid.as_u32() as usize)) else {
            break;
        };
        if let Some(gv) = &p_item.initial_value {
            let p_len = p_item.ty.static_byte_size().max(1) as usize;
            let p_desc = MoveFieldDesc {
                ty: p_item.ty.clone(),
                ..desc.clone()
            };
            let mut p_buf = vec![desc.overpunch.space_byte(); p_len];
            let rel = (item
                .byte_offset
                .as_u32()
                .saturating_sub(p_item.byte_offset.as_u32())) as usize;
            return encode_const_for_program(gv, &mut p_buf, &p_desc, prog, interner).map(|()| {
                p_buf
                    .get(rel..rel.saturating_add(elem_len))
                    .map(<[u8]>::to_vec)
            });
        }
        cur_p = p_item.parent;
    }
    Ok(None)
}

/// Copies `bytes` left-aligned into `slice`, padding remaining trailing positions with `space_byte`.
///
/// # Arguments
///
/// * `bytes` - Source literal byte slice.
/// * `slice` - Destination storage slice.
/// * `space_byte` - Active space pad byte (`0x20` ASCII, `0x40` EBCDIC).
pub(super) fn copy_raw_space_padded(bytes: &[u8], slice: &mut [u8], space_byte: u8) {
    slice.fill(space_byte);
    let n = bytes.len().min(slice.len());
    for (dst_b, &src_b) in slice.iter_mut().zip(bytes.iter().take(n)) {
        *dst_b = src_b;
    }
}

/// Resolves `(low_value_byte, high_value_byte)` from `prog.collating_sequence` when present.
///
/// # Arguments
///
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub fn program_collation_extremes(prog: &HirProgram) -> Option<(u8, u8)> {
    let alpha = prog
        .collating_sequence
        .and_then(|idx| prog.alphabets.get(idx))?;
    let mut tbl = [0_u8; 256];
    for (i, slot) in tbl.iter_mut().enumerate() {
        let fallback_rank = u8::try_from(i).unwrap_or(0);
        *slot = alpha.ranks.get(i).copied().unwrap_or(fallback_rank);
    }
    Some(
        coblang_rt_core::field_ops::collation_extreme_bytes_for_style(
            &tbl,
            prog.formatting.display_style,
        ),
    )
}

/// Encodes `val` into `slice` using `prog`-level ISO `VALUE` justification and collation rules.
///
/// # Arguments
///
/// * `val` - Constant `VALUE` payload.
/// * `slice` - Mutable target element bytes.
/// * `desc` - Field descriptor.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if numeric literal parsing or symbol interner lookup fails.
pub(super) fn encode_const_for_program(
    val: &HirConstValue,
    slice: &mut [u8],
    desc: &MoveFieldDesc,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Result<()> {
    if let HirConstValue::Bytes(bytes) = val
        && prog.formatting.sign_convention != HirSignConvention::IbmMainframe
        && matches!(
            desc.ty,
            HirType::Alphabetic {
                justified: coblang_hir::JustifiedSpec::Right,
                ..
            } | HirType::Alphanumeric {
                justified: coblang_hir::JustifiedSpec::Right,
                ..
            }
        )
    {
        copy_raw_space_padded(bytes, slice, desc.overpunch.space_byte());
        return Ok(());
    }
    if let HirConstValue::Figurative(
        fig @ (coblang_hir::HirFigurative::Space
        | coblang_hir::HirFigurative::LowValue
        | coblang_hir::HirFigurative::HighValue
        | coblang_hir::HirFigurative::Quote),
    ) = val
        && matches!(desc.ty, HirType::ZonedDecimal { .. })
    {
        if desc.overpunch == OverpunchDialect::MicroFocus {
            return execute_move(
                MoveSource::Figurative(coblang_hir::HirFigurative::Zero),
                slice,
                desc,
            );
        }
        let fill_b = match fig {
            coblang_hir::HirFigurative::Space => desc.overpunch.space_byte(),
            coblang_hir::HirFigurative::LowValue => {
                program_collation_extremes(prog).map_or(0x00, |(lb, _)| lb)
            }
            coblang_hir::HirFigurative::HighValue => {
                program_collation_extremes(prog).map_or(0xFF, |(_, hb)| hb)
            }
            _ => {
                if desc.overpunch == OverpunchDialect::EbcdicIbm {
                    0x7F
                } else {
                    b'"'
                }
            }
        };
        slice.fill(fill_b);
        return Ok(());
    }
    if let HirConstValue::Figurative(
        fig @ (coblang_hir::HirFigurative::LowValue | coblang_hir::HirFigurative::HighValue),
    ) = val
        && let Some((low_b, high_b)) = program_collation_extremes(prog)
        && !matches!(
            desc.ty,
            HirType::National { .. }
                | HirType::NationalEdited { .. }
                | HirType::Utf8 { .. }
                | HirType::Utf8Chars { .. }
        )
    {
        slice.fill(if *fig == coblang_hir::HirFigurative::LowValue {
            low_b
        } else {
            high_b
        });
        return Ok(());
    }
    encode_const_into_slice_for_endian(
        val,
        slice,
        desc,
        prog.formatting.target_endianness,
        interner,
    )
}

/// Serializes a [`DecodedTableSortPlan`] byte vector for an in-memory `HirStmt::SortTable` operation.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirSortTableSpec`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub fn build_serialized_table_sort_plan(spec: &HirSortTableSpec, prog: &HirProgram) -> Vec<u8> {
    let collating_ranks = spec.collating_ranks.as_ref().map(|ranks| {
        let mut tbl = [0_u8; 256];
        for (i, slot) in tbl.iter_mut().enumerate() {
            let fallback_rank = u8::try_from(i).unwrap_or(0);
            *slot = ranks.get(i).copied().unwrap_or(fallback_rank);
        }
        tbl
    });
    let keys = spec
        .keys
        .iter()
        .map(|tk| RuntimeTableSortKey {
            direction: tk.direction,
            rel_offset: tk.rel_offset,
            byte_len: tk.byte_len.max(1),
            spec: make_runtime_field_spec(tk.ty.clone(), prog.formatting),
        })
        .collect();
    encode_table_sort_plan(&DecodedTableSortPlan {
        stride: spec.stride.max(1),
        collating_ranks,
        keys,
    })
}
