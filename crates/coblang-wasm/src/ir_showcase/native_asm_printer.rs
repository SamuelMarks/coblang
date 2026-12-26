//! Cohesive `native_asm_printer` submodule for `ir_showcase`.

use super::{ConstInitBytes, FieldSlabEntry, IrArithTarget, IrOp, IrSourceLoc, LowerCtx};
use coblang_common::{ColumnNumber, DataItemId, LineNumber, PointerByteWidth, Result, SourceSpan};
use coblang_decimal::FixedDecimal;
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    Comp6Mode, FloatBinaryWidth, FloatDecimalWidth, HirBinOp, HirCondition, HirConstValue,
    HirDecimalSign, HirExpr, HirFigurative, HirPlace, HirRelOp, HirRounding, HirStmt,
    HirTruthValue, HirType, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_pic::{MoveFieldDesc, MoveSource, execute_move, format_field_for_display};
use std::fmt::Write as _;

/// Initializes an elementary field's default storage bytes (`0` for numeric/pointer/index, `SPACE` for character)
/// when `-fdefaultbyte` was not explicitly configured.
///
/// # Arguments
///
/// * `slab` - Mutable backing storage slab.
/// * `offset` - Starting byte offset.
/// * `elem_len` - Single-occurrence byte length.
/// * `total_len` - Total byte length across occurrences.
/// * `desc` - [`MoveFieldDesc`] of the elementary item.
/// * `explicit_default` - Optional `-fdefaultbyte` override.
pub(super) fn initialize_elementary_default(
    slab: &mut [u8],
    offset: usize,
    elem_len: usize,
    total_len: usize,
    desc: &MoveFieldDesc,
    explicit_default: Option<u8>,
) {
    if explicit_default.is_some() {
        return;
    }
    let fig = match desc.ty {
        HirType::ZonedDecimal { .. }
        | HirType::PackedDecimal { .. }
        | HirType::BinaryInt { .. }
        | HirType::FloatBinary { .. }
        | HirType::FloatDecimal { .. } => HirFigurative::Zero,
        HirType::Pointer
        | HirType::ProgramPointer
        | HirType::Index
        | HirType::ObjectRef { .. }
        | HirType::Bit { .. } => HirFigurative::LowValue,
        _ => HirFigurative::Space,
    };
    let count = (total_len / elem_len.max(1)).max(1);
    for occ in 0..count {
        let start = offset.saturating_add(occ.saturating_mul(elem_len));
        let end = start.saturating_add(elem_len);
        let _init: Option<Result<()>> = slab
            .get_mut(start..end)
            .map(|dst| execute_move(MoveSource::Figurative(fig.clone()), dst, desc));
    }
}

/// Encodes a [`HirConstValue`] initializer across all occurrences of `[offset .. offset + total_len]`.
///
/// # Arguments
///
/// * `slab` - Mutable backing storage slab.
/// * `offset` - Starting byte offset.
/// * `elem_len` - Single-occurrence byte length.
/// * `total_len` - Total byte length across occurrences.
/// * `val` - Compile-time [`HirConstValue`].
/// * `desc` - Target [`MoveFieldDesc`].
/// * `interner` - [`SymbolInterner`] resolving decimal/float literal text.
pub fn apply_const_initializer(
    slab: &mut [u8],
    offset: usize,
    elem_len: usize,
    total_len: usize,
    val: &HirConstValue,
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) {
    let mut single_buf = vec![desc.overpunch.space_byte(); elem_len.max(1)];
    encode_const_into_slice(val, &mut single_buf, desc, interner);
    let count = (total_len / elem_len.max(1)).max(1);
    for occ in 0..count {
        let start = offset.saturating_add(occ.saturating_mul(elem_len));
        let end = start.saturating_add(elem_len);
        let _copied: Option<()> = slab
            .get_mut(start..end)
            .map(|dst| dst.copy_from_slice(&single_buf));
    }
}

/// Encodes one [`HirConstValue`] into `dst` according to `desc`.
///
/// # Arguments
///
/// * `val` - Constant payload.
/// * `dst` - Destination elementary field buffer.
/// * `desc` - Target [`MoveFieldDesc`].
/// * `interner` - [`SymbolInterner`] resolving literal symbols.
pub fn encode_const_into_slice(
    val: &HirConstValue,
    dst: &mut [u8],
    desc: &MoveFieldDesc,
    interner: &SymbolInterner,
) {
    match val {
        HirConstValue::Bytes(bytes) => {
            let _ignored = execute_move(MoveSource::AlphanumericLiteral(bytes), dst, desc);
        }
        HirConstValue::NationalBytes(bytes) => {
            let mut le = bytes.clone();
            for pair in le.as_chunks_mut::<2>().0 {
                pair.reverse();
            }
            let _ignored = execute_move(MoveSource::NationalLiteralUtf16Le(&le), dst, desc);
        }
        HirConstValue::Utf8Bytes(bytes) => {
            let _ignored = execute_move(MoveSource::Utf8Literal(bytes), dst, desc);
        }
        HirConstValue::Figurative(fig) => {
            let _ignored = execute_move(MoveSource::Figurative(fig.clone()), dst, desc);
        }
        HirConstValue::Decimal { text, scale, sign } => {
            let decimal_val = parse_hir_const_decimal(*text, *scale, *sign, interner);
            let _ignored = execute_move(MoveSource::Decimal(decimal_val), dst, desc);
        }
        HirConstValue::Float(sym) => {
            let raw = interner.resolve_original(*sym).unwrap_or("0");
            let decimal_val = FixedDecimal::parse_str(raw).unwrap_or(FixedDecimal::ZERO);
            let _ignored = execute_move(MoveSource::Decimal(decimal_val), dst, desc);
        }
    }
}

/// Parses a [`HirConstValue::Decimal`] triplet into an exact [`FixedDecimal`].
///
/// # Arguments
///
/// * `text_sym` - Interned digit string symbol.
/// * `scale` - Declared decimal [`coblang_common::ScaleFactor`].
/// * `sign` - Explicit [`HirDecimalSign`].
/// * `interner` - [`SymbolInterner`].
#[must_use]
pub fn parse_hir_const_decimal(
    text_sym: coblang_common::SymbolId,
    scale: coblang_common::ScaleFactor,
    sign: HirDecimalSign,
    interner: &SymbolInterner,
) -> FixedDecimal {
    let raw = interner.resolve_original(text_sym).unwrap_or("0");
    if raw.contains('.') {
        let parsed = FixedDecimal::parse_str(raw).unwrap_or(FixedDecimal::ZERO);
        return match sign {
            HirDecimalSign::Negative if !parsed.is_negative() => parsed.negated(),
            _ => parsed,
        };
    }
    let mag: i128 = raw.trim().parse().unwrap_or(0);
    let signed_mag = match sign {
        HirDecimalSign::Negative => -mag,
        _ => mag,
    };
    FixedDecimal::from_i128_scaled(signed_mag, scale)
}

/// Pre-encodes a constant [`HirExpr::Const`] `MOVE` into `entry`'s byte representation for `-O1`+ folding.
///
/// # Arguments
///
/// * `src` - Source [`HirExpr`].
/// * `entry` - Destination [`FieldSlabEntry`].
/// * `interner` - [`SymbolInterner`].
pub(super) fn try_preencode_const_move(
    src: &HirExpr,
    entry: &FieldSlabEntry,
    interner: &SymbolInterner,
) -> Option<ConstInitBytes> {
    let HirExpr::Const { value, .. } = src else {
        return None;
    };
    let mut encoded_dst = vec![entry.desc.overpunch.space_byte(); entry.single_byte_size];
    encode_const_into_slice(value, &mut encoded_dst, &entry.desc, interner);
    let disp_res = format_field_for_display(&encoded_dst, &entry.desc);
    let display_text =
        String::from_utf8_lossy(disp_res.as_deref().unwrap_or(&encoded_dst)).into_owned();
    Some(ConstInitBytes {
        dst_item: entry.id,
        encoded_dst,
        display_text,
    })
}

/// Returns `(usage_label, pic_summary)` describing `ty` for MLIR `cobol.field_decl` and debugger watch items.
///
/// # Arguments
///
/// * `ty` - Resolved [`HirType`].
/// * `ptr_width` - Active target [`PointerByteWidth`].
#[must_use]
pub fn describe_hir_type(ty: &HirType, ptr_width: PointerByteWidth) -> (&'static str, String) {
    match ty {
        HirType::Alphabetic { byte_len, .. } => ("USAGE DISPLAY", format!("A({byte_len})")),
        HirType::Alphanumeric { byte_len, .. } => ("USAGE DISPLAY", format!("X({byte_len})")),
        HirType::AlphanumericEdited { byte_len, .. } => {
            ("ALPHANUMERIC-EDITED", format!("X-EDITED({byte_len})"))
        }
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let s = if *sign == NumericSignSpec::Unsigned {
                ""
            } else {
                "S"
            };
            (
                "USAGE DISPLAY",
                format_decimal_pic(s, digits.get(), scale.get()),
            )
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            unsigned_comp6,
        } => {
            let usage = match unsigned_comp6 {
                Comp6Mode::StandardComp3 => "COMP-3",
                Comp6Mode::UnsignedComp6 => "COMP-6",
            };
            let s = if *sign == Signedness::Signed { "S" } else { "" };
            (usage, format_decimal_pic(s, digits.get(), scale.get()))
        }
        HirType::BinaryInt {
            digits,
            scale,
            sign,
            trunc,
            ..
        } => {
            let usage = match trunc {
                TruncationPolicy::FullBinaryRange => "COMP-5",
                TruncationPolicy::TruncateToPic | TruncationPolicy::BinaryNoTrunc => "BINARY",
            };
            let s = if *sign == Signedness::Signed { "S" } else { "" };
            (usage, format_decimal_pic(s, digits.get(), scale.get()))
        }
        HirType::NumericEdited {
            byte_len,
            digits,
            scale,
            ..
        } => (
            "NUMERIC-EDITED",
            format!("EDITED({}d,s{},{}B)", digits.get(), scale.get(), byte_len),
        ),
        HirType::FloatBinary { width } => match width {
            FloatBinaryWidth::Bits32 => ("COMP-1", String::from("FLOAT-SHORT")),
            FloatBinaryWidth::Bits64 => ("COMP-2", String::from("FLOAT-LONG")),
            FloatBinaryWidth::Bits128 => ("FLOAT-EXTENDED", String::from("FLOAT-EXTENDED")),
        },
        HirType::FloatDecimal { width } => match width {
            FloatDecimalWidth::Decimal64 => ("FLOAT-DECIMAL-16", String::from("DEC64")),
            FloatDecimalWidth::Decimal128 => ("FLOAT-DECIMAL-34", String::from("DEC128")),
        },
        HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => {
            ("USAGE NATIONAL", format!("N({char_len})"))
        }
        HirType::Utf8 { byte_len } => ("USAGE UTF-8", format!("UTF8({byte_len}B)")),
        HirType::Utf8Chars { max_chars, .. } => ("PIC U(n)", format!("U({max_chars})")),
        HirType::Bit { bit_len } => ("USAGE BIT", format!("1({bit_len})")),
        HirType::Pointer | HirType::ProgramPointer => {
            ("USAGE POINTER", format!("PTR({}B)", ptr_width.as_u32()))
        }
        HirType::Index => ("USAGE INDEX", format!("IDX({}B)", ptr_width.as_u32())),
        HirType::ObjectRef { .. } => ("OBJECT REFERENCE", format!("OBJ({}B)", ptr_width.as_u32())),
        HirType::Group {
            static_byte_len, ..
        } => ("GROUP", format!("GROUP({static_byte_len}B)")),
    }
}

/// Formats a compact `PICTURE` descriptor string (e.g. `"S9(7)V9(2)"` or `"9(5)"`).
///
/// # Arguments
///
/// * `sign_prefix` - `""` or `"S"`.
/// * `digits` - Total decimal digits.
/// * `scale` - Decimal scale factor.
pub(super) fn format_decimal_pic(sign_prefix: &str, digits: u8, scale: i16) -> String {
    if scale > 0 && scale < i16::from(digits) {
        let frac = u8::try_from(scale).unwrap_or(0);
        let int_d = digits.saturating_sub(frac);
        format!("{sign_prefix}9({int_d})V9({frac})")
    } else if scale > 0 {
        format!("{sign_prefix}V9({digits})S({scale})")
    } else if scale < 0 {
        format!("{sign_prefix}9({digits})P({})", -scale)
    } else {
        format!("{sign_prefix}9({digits})")
    }
}

/// Resolves a [`SourceSpan`] to an [`IrSourceLoc`] against `source_map`.
///
/// # Arguments
///
/// * `span` - HIR [`SourceSpan`].
/// * `source_map` - [`SourceMap`] containing source text.
/// * `fallback_file` - Display filename when `span` cannot be resolved.
pub(super) fn resolve_ir_loc(
    span: SourceSpan,
    source_map: &SourceMap,
    fallback_file: &str,
) -> IrSourceLoc {
    if let Ok(resolved) = source_map.resolve_span(span) {
        IrSourceLoc {
            file: resolved.file_path,
            line: resolved.line,
            column: resolved.column,
            track_correlation: span.len.as_u32() > 0 || span.start.as_u32() > 0,
        }
    } else {
        IrSourceLoc {
            file: String::from(fallback_file),
            line: LineNumber::ONE,
            column: ColumnNumber::ONE,
            track_correlation: false,
        }
    }
}

/// Sanitizes an arbitrary COBOL identifier into a valid lowercase IR/ASM symbol `[a-z0-9_]+`.
///
/// # Arguments
///
/// * `raw` - Raw COBOL program, paragraph, or field name.
#[must_use]
pub fn sanitize_ir_symbol(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 's');
    }
    out
}

/// Returns `(simple_item_id, label, slab_offset, byte_len)` for `place`.
///
/// # Arguments
///
/// * `place` - Lowered [`HirPlace`].
/// * `ctx` - Lowering context.
pub(super) fn describe_place(
    place: &HirPlace,
    ctx: &LowerCtx<'_>,
) -> (Option<DataItemId>, String, usize, usize) {
    let simple = (place.subscripts.is_empty() && place.refmod.is_none()).then_some(place.item);
    ctx.slabs.field(place.item).map_or_else(
        || {
            (
                None,
                format!("item_{}", place.item.as_u32()),
                place.static_offset.as_u32() as usize,
                (place.effective_ty.static_byte_size() as usize).max(1),
            )
        },
        |entry| {
            let mut label = entry.name.clone();
            if !place.subscripts.is_empty() {
                let subs: Vec<String> = place
                    .subscripts
                    .iter()
                    .map(|(e, _)| format_hir_expr(e, ctx))
                    .collect();
                let _ignored = write!(label, "({})", subs.join(", "));
            }
            if let Some(rm) = &place.refmod {
                let off_s = format_hir_expr(&rm.offset, ctx);
                let len_s = rm
                    .length
                    .as_deref()
                    .map_or_else(String::new, |l| format_hir_expr(l, ctx));
                let _ignored = write!(label, "({off_s}:{len_s})");
            }
            (simple, label, entry.slab_offset, entry.single_byte_size)
        },
    )
}

/// Formats a [`HirExpr`] as a concise human-readable IR summary string.
///
/// # Arguments
///
/// * `expr` - Source [`HirExpr`].
/// * `ctx` - Lowering context.
pub(super) fn format_hir_expr(expr: &HirExpr, ctx: &LowerCtx<'_>) -> String {
    match expr {
        HirExpr::Place(p) => describe_place(p, ctx).1,
        HirExpr::AddressOf(p) => format!("&{}", describe_place(p, ctx).1),
        HirExpr::LengthOf(p) => format!("len({})", describe_place(p, ctx).1),
        HirExpr::Const { value, .. } => format_const_value(value, ctx.interner),
        HirExpr::Neg(inner) => format!("-({})", format_hir_expr(inner, ctx)),
        HirExpr::Binary { op, lhs, rhs, .. } => {
            let op_s = match op {
                HirBinOp::Add => "+",
                HirBinOp::Sub => "-",
                HirBinOp::Mul => "*",
                HirBinOp::Div => "/",
                HirBinOp::Pow => "**",
                HirBinOp::Concat => "&",
                HirBinOp::BitAnd => "B-AND",
                HirBinOp::BitOr => "B-OR",
                HirBinOp::BitXor => "B-XOR",
                HirBinOp::BitShiftLeft => "<<",
                HirBinOp::BitShiftRight => ">>",
                HirBinOp::BitRotateLeft => "rol",
                HirBinOp::BitRotateRight => "ror",
            };
            format!(
                "({} {op_s} {})",
                format_hir_expr(lhs, ctx),
                format_hir_expr(rhs, ctx)
            )
        }
        HirExpr::CallFunction { name, args, .. } => {
            let fn_name = ctx.interner.resolve_canonical(*name).unwrap_or("FN");
            format!("{fn_name}({} args)", args.len())
        }
        HirExpr::M12Call(call) => format!("intrinsic({} args)", call.args.len()),
        HirExpr::M20(_) => String::from("m20_expr"),
    }
}

/// Formats a [`HirConstValue`] as a concise textual literal summary.
///
/// # Arguments
///
/// * `val` - Constant value.
/// * `interner` - [`SymbolInterner`].
pub(super) fn format_const_value(val: &HirConstValue, interner: &SymbolInterner) -> String {
    match val {
        HirConstValue::Bytes(b) | HirConstValue::Utf8Bytes(b) => {
            format!("\"{}\"", String::from_utf8_lossy(b))
        }
        HirConstValue::NationalBytes(b) => format!("N\"<{}B>\"", b.len()),
        HirConstValue::Decimal { text, scale, sign } => {
            parse_hir_const_decimal(*text, *scale, *sign, interner).to_string()
        }
        HirConstValue::Float(s) => String::from(interner.resolve_original(*s).unwrap_or("0.0")),
        HirConstValue::Figurative(fig) => match fig {
            HirFigurative::Zero => String::from("ZERO"),
            HirFigurative::Space => String::from("SPACE"),
            HirFigurative::HighValue => String::from("HIGH-VALUE"),
            HirFigurative::LowValue => String::from("LOW-VALUE"),
            HirFigurative::Quote => String::from("QUOTE"),
            HirFigurative::Null => String::from("NULL"),
            HirFigurative::All(p) => format!("ALL \"{}\"", String::from_utf8_lossy(p)),
        },
    }
}

/// Formats a [`HirCondition`] as a concise boolean predicate string.
///
/// # Arguments
///
/// * `cond` - Source [`HirCondition`].
/// * `ctx` - Lowering context.
pub(super) fn format_hir_cond(cond: &HirCondition, ctx: &LowerCtx<'_>) -> String {
    match cond {
        HirCondition::BoolConst(HirTruthValue::True) => String::from("true"),
        HirCondition::BoolConst(HirTruthValue::False) => String::from("false"),
        HirCondition::Compare { op, lhs, rhs } => {
            let op_s = match op {
                HirRelOp::Eq => "==",
                HirRelOp::Ne => "!=",
                HirRelOp::Lt => "<",
                HirRelOp::Le => "<=",
                HirRelOp::Gt => ">",
                HirRelOp::Ge => ">=",
            };
            format!(
                "{} {op_s} {}",
                format_hir_expr(lhs, ctx),
                format_hir_expr(rhs, ctx)
            )
        }
        HirCondition::ClassCheck { expr, class_name } => {
            let cname = ctx
                .interner
                .resolve_canonical(*class_name)
                .unwrap_or("NUMERIC");
            format!("is_{cname}({})", format_hir_expr(expr, ctx))
        }
        HirCondition::Omitted { item } => format!("omitted(item_{})", item.as_u32()),
        HirCondition::Switch {
            switch_index,
            expected,
        } => format!("switch_{switch_index}=={expected:?}"),
        HirCondition::Not(inner) => format!("!({})", format_hir_cond(inner, ctx)),
        HirCondition::And(a, b) => {
            format!(
                "({} && {})",
                format_hir_cond(a, ctx),
                format_hir_cond(b, ctx)
            )
        }
        HirCondition::Xor(a, b) => {
            format!(
                "({} ^ {})",
                format_hir_cond(a, ctx),
                format_hir_cond(b, ctx)
            )
        }
        HirCondition::Or(a, b) => {
            format!(
                "({} || {})",
                format_hir_cond(a, ctx),
                format_hir_cond(b, ctx)
            )
        }
    }
}

/// Converts HIR `(HirPlace, HirRounding)` targets into [`IrArithTarget`] records.
///
/// # Arguments
///
/// * `targets` - Target place & rounding pairs.
/// * `ctx` - Lowering context.
pub(super) fn collect_arith_targets(
    targets: &[(HirPlace, HirRounding)],
    ctx: &LowerCtx<'_>,
) -> Vec<IrArithTarget> {
    targets
        .iter()
        .map(|(pl, rnd)| {
            let (_, name, offset, _) = describe_place(pl, ctx);
            let (digits, scale) = extract_type_digits_scale(&pl.effective_ty);
            IrArithTarget {
                item_id: pl.item,
                name,
                offset,
                digits,
                scale,
                rounding: *rnd,
            }
        })
        .collect()
}

/// Extracts `(digits, scale)` from a numeric [`HirType`].
///
/// # Arguments
///
/// * `ty` - HIR storage type.
pub(super) const fn extract_type_digits_scale(ty: &HirType) -> (u8, i16) {
    match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
        | HirType::BinaryInt { digits, scale, .. }
        | HirType::NumericEdited { digits, scale, .. } => (digits.get(), scale.get()),
        _ => (18, 0),
    }
}

/// Estimates the worst-case decimal digit width across `targets` and `expr` (`1..=38`).
///
/// # Arguments
///
/// * `targets` - Receiving arithmetic targets.
/// * `expr` - Evaluated [`HirExpr`].
/// * `ctx` - Lowering context.
pub(super) fn estimate_arith_digits(
    targets: &[IrArithTarget],
    expr: &HirExpr,
    ctx: &LowerCtx<'_>,
) -> u8 {
    let mut max_d = targets.iter().map(|t| t.digits).max().unwrap_or(9);
    max_d = max_d.max(estimate_expr_digits(expr, ctx));
    max_d
}

/// Estimates decimal digit width required by `expr`.
///
/// # Arguments
///
/// * `expr` - Expression tree.
/// * `ctx` - Lowering context.
pub(super) fn estimate_expr_digits(expr: &HirExpr, ctx: &LowerCtx<'_>) -> u8 {
    match expr {
        HirExpr::Place(p) => extract_type_digits_scale(&p.effective_ty).0,
        HirExpr::Const {
            value: HirConstValue::Decimal { text, .. },
            ..
        } => {
            let s = ctx.interner.resolve_original(*text).unwrap_or("0");
            u8::try_from(s.bytes().filter(u8::is_ascii_digit).count()).unwrap_or(9)
        }
        HirExpr::Neg(inner) => estimate_expr_digits(inner, ctx),
        HirExpr::Binary { op, lhs, rhs, .. } => {
            let dl = estimate_expr_digits(lhs, ctx);
            let dr = estimate_expr_digits(rhs, ctx);
            if *op == HirBinOp::Mul {
                dl.saturating_add(dr).min(38)
            } else {
                dl.max(dr)
            }
        }
        _ => 9,
    }
}

/// Classifies the top-level operator of `expr` into `"add"`, `"sub"`, `"mul"`, `"div"`, or `"compute"`.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
pub(super) const fn classify_arith_expr_op(expr: &HirExpr) -> &'static str {
    match expr {
        HirExpr::Binary {
            op: HirBinOp::Add, ..
        } => "add",
        HirExpr::Binary {
            op: HirBinOp::Sub, ..
        } => "sub",
        HirExpr::Binary {
            op: HirBinOp::Mul, ..
        } => "mul",
        HirExpr::Binary {
            op: HirBinOp::Div, ..
        } => "div",
        _ => "compute",
    }
}

/// Detects whether `expr` divides by a power of 10 (`10^k`, `1 <= k <= 18`) or rescales fractional digits.
///
/// # Arguments
///
/// * `expr` - Arithmetic [`HirExpr`].
/// * `targets` - Arithmetic receiving targets.
/// * `interner` - [`SymbolInterner`].
pub(super) fn detect_pow10_divisor(
    expr: &HirExpr,
    targets: &[IrArithTarget],
    interner: &SymbolInterner,
) -> Option<u8> {
    if let HirExpr::Binary {
        op: HirBinOp::Div,
        rhs,
        ..
    } = expr
        && let Some(k) = detect_const_pow10(rhs, interner)
    {
        return Some(k);
    }
    targets.iter().find_map(|t| {
        if t.scale > 0 && t.rounding != HirRounding::Truncate {
            u8::try_from(t.scale)
                .ok()
                .filter(|&k| (1..=18).contains(&k))
        } else {
            None
        }
    })
}

/// Checks if `expr` is a positive integer constant equal to $10^k$ (`1 <= k <= 18`), returning `Some(k)`.
///
/// # Arguments
///
/// * `expr` - Candidate divisor [`HirExpr`].
/// * `interner` - [`SymbolInterner`].
pub(super) fn detect_const_pow10(expr: &HirExpr, interner: &SymbolInterner) -> Option<u8> {
    let HirExpr::Const {
        value: HirConstValue::Decimal { text, scale, sign },
        ..
    } = expr
    else {
        return None;
    };
    if scale.get() != 0 {
        return None;
    }
    let val = parse_hir_const_decimal(*text, *scale, *sign, interner)
        .mantissa()
        .to_i128()
        .unwrap_or(0);
    if val < 10 {
        return None;
    }
    let mut cur = val;
    let mut k = 0_u8;
    while cur > 1 && cur % 10 == 0 {
        cur /= 10;
        k += 1;
    }
    (cur == 1 && (1..=18).contains(&k)).then_some(k)
}

/// Extracts `Some(DataItemId)` when `expr` is a direct unsubscripted, non-refmodded [`HirExpr::Place`].
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
pub(super) fn extract_simple_place_id(expr: &HirExpr) -> Option<DataItemId> {
    let HirExpr::Place(pl) = expr else {
        return None;
    };
    (pl.subscripts.is_empty() && pl.refmod.is_none()).then_some(pl.item)
}

/// Extracts constant display text when `expr` is a compile-time literal.
///
/// # Arguments
///
/// * `expr` - `DISPLAY` operand [`HirExpr`].
/// * `interner` - [`SymbolInterner`].
pub(super) fn extract_const_display_str(
    expr: &HirExpr,
    interner: &SymbolInterner,
) -> Option<String> {
    let HirExpr::Const { value, .. } = expr else {
        return None;
    };
    match value {
        HirConstValue::Bytes(b) | HirConstValue::Utf8Bytes(b) => {
            Some(String::from_utf8_lossy(b).into_owned())
        }
        HirConstValue::Decimal { text, scale, sign } => {
            Some(parse_hir_const_decimal(*text, *scale, *sign, interner).to_string())
        }
        HirConstValue::Figurative(HirFigurative::Space) => Some(String::from(" ")),
        HirConstValue::Figurative(HirFigurative::Zero) => Some(String::from("0")),
        HirConstValue::Figurative(HirFigurative::Quote) => Some(String::from("\"")),
        _ => None,
    }
}

/// Classifies non-core HIR statements into `(mlir_op, rt_symbol, detail, span)` tuples.
///
/// # Arguments
///
/// * `stmt` - Fallback [`HirStmt`].
/// * `ctx` - Lowering context.
pub(super) fn classify_other_stmt(
    stmt: &HirStmt,
    ctx: &LowerCtx<'_>,
) -> (&'static str, &'static str, String, SourceSpan) {
    match stmt {
        HirStmt::Initialize { targets, span, .. } => (
            "cobol.init",
            "__coblang_rt_init",
            format!("targets={}", targets.len()),
            *span,
        ),
        HirStmt::Jump { targets, span, .. } => (
            "cobol.goto",
            "__coblang_rt_goto",
            format!("targets={}", targets.len()),
            *span,
        ),
        HirStmt::FlowExit { kind, span } => (
            "cobol.flow_exit",
            "__coblang_rt_flow_exit",
            format!("{kind:?}"),
            *span,
        ),
        HirStmt::SortTable(spec) => (
            "cobol.sort_merge",
            "__coblang_rt_sort_table",
            format!("keys={}", spec.keys.len()),
            spec.span,
        ),
        _ => (
            "cobol.rt_dispatch",
            "__coblang_rt_dispatch",
            String::from("extended_stmt"),
            ctx.prog.span,
        ),
    }
}

/// Returns the [`IrSourceLoc`] carried by `op`.
///
/// # Arguments
///
/// * `op` - Lowered [`IrOp`].
pub(super) const fn op_loc(op: &IrOp) -> &IrSourceLoc {
    match op {
        IrOp::Move(mv) => &mv.loc,
        IrOp::Arith(arith) => &arith.loc,
        IrOp::StringManip(sm) => &sm.loc,
        IrOp::JsonGenerate(jg) => &jg.loc,
        IrOp::If { loc, .. }
        | IrOp::Loop { loc, .. }
        | IrOp::Perform { loc, .. }
        | IrOp::Display { loc, .. }
        | IrOp::Return { loc, .. }
        | IrOp::RuntimeDispatch { loc, .. } => loc,
    }
}

/// Formats `loc("<file>":<line>:<col>)` for MLIR operations.
///
/// # Arguments
///
/// * `loc` - Source location metadata.
pub(super) fn format_mlir_loc(loc: &IrSourceLoc) -> String {
    format!(
        "loc(\"{}\":{}:{})",
        escape_mlir_str(&loc.file),
        loc.line.get(),
        loc.column.get()
    )
}

/// Escapes `\` and `"` plus ASCII control characters for MLIR/LLVM quoted string attributes.
///
/// # Arguments
///
/// * `raw` - Raw string slice.
pub(super) fn escape_mlir_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ignored = write!(out, "\\{:02X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// Formats up to `max_bytes` of `bytes` as uppercase hexadecimal (`"F0F1..."`).
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
/// * `max_bytes` - Maximum byte prefix to render.
#[must_use]
pub fn format_hex_preview(bytes: &[u8], max_bytes: usize) -> String {
    let slice = bytes.get(..bytes.len().min(max_bytes)).unwrap_or(bytes);
    let mut out = String::with_capacity(slice.len() * 2 + 3);
    for &b in slice {
        let _ignored = write!(out, "{b:02X}");
    }
    if bytes.len() > max_bytes {
        out.push_str("...");
    }
    out
}

/// Formats `bytes` as an LLVM IR `c"..."` byte-array literal.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
pub(super) fn format_llvm_byte_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
            out.push(char::from(b));
        } else {
            let _ignored = write!(out, "\\{b:02X}");
        }
    }
    out
}

/// Formats `bytes` as a `.wat` `(data ...)` escaped byte string.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
pub(super) fn format_wat_byte_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
            out.push(char::from(b));
        } else {
            let _ignored = write!(out, "\\{b:02x}");
        }
    }
    out
}

/// Formats up to `max_bytes` of `bytes` as comma-separated decimal integers for `.byte` directives.
///
/// # Arguments
///
/// * `bytes` - Raw byte slice.
/// * `max_bytes` - Maximum count of bytes emitted inline.
pub(super) fn format_csv_bytes(bytes: &[u8], max_bytes: usize) -> String {
    let slice = bytes.get(..bytes.len().min(max_bytes)).unwrap_or(bytes);
    let parts: Vec<String> = slice.iter().map(u8::to_string).collect();
    parts.join(", ")
}

/// Packs up to the first 8 bytes of `bytes` into a little-endian `u64` immediate.
///
/// # Arguments
///
/// * `bytes` - Folded constant storage bytes.
pub(super) fn pack_first_u64_le(bytes: &[u8]) -> u64 {
    let mut arr = [0_u8; 8];
    for (dst, &src) in arr.iter_mut().zip(bytes.iter()) {
        *dst = src;
    }
    u64::from_le_bytes(arr)
}

/// Formats comma-separated arithmetic target labels.
///
/// # Arguments
///
/// * `targets` - Slice of [`IrArithTarget`] descriptors.
pub(super) fn format_target_list(targets: &[IrArithTarget]) -> String {
    let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
    names.join(", ")
}

/// Returns the MLIR `arith.*` mnemonic for a promoted `FastDecimal` integer operation.
///
/// # Arguments
///
/// * `op_kind` - Arithmetic operation kind tag.
pub(super) fn mlir_fast_arith_mnemonic(op_kind: &str) -> &'static str {
    match op_kind {
        "sub" => "arith.subi",
        "mul" => "arith.muli",
        "div" | "div_rem" => "arith.divsi",
        _ => "arith.addi",
    }
}

/// Returns the LLVM IR integer instruction mnemonic for a promoted `FastDecimal` operation.
///
/// # Arguments
///
/// * `op_kind` - Arithmetic operation kind tag.
pub(super) fn llvm_fast_arith_mnemonic(op_kind: &str) -> &'static str {
    match op_kind {
        "sub" => "sub",
        "mul" => "mul",
        "div" | "div_rem" => "sdiv",
        _ => "add",
    }
}

/// Returns the canonical lowercase string for a [`HirRounding`] mode.
///
/// # Arguments
///
/// * `rnd` - COBOL [`HirRounding`] mode.
pub(super) const fn rounding_label(rnd: HirRounding) -> &'static str {
    match rnd {
        HirRounding::Truncate => "truncate",
        HirRounding::NearestAwayFromZero => "nearest_away_from_zero",
        HirRounding::NearestEven => "nearest_even",
        HirRounding::NearestTowardZero => "nearest_toward_zero",
        HirRounding::Prohibited => "prohibited",
        HirRounding::TowardGreater => "toward_greater",
        HirRounding::TowardLesser => "toward_lesser",
        HirRounding::AwayFromZero => "away_from_zero",
    }
}

/// Appends an unsigned 32-bit LEB128 integer to `out`.
///
/// # Arguments
///
/// * `out` - Destination WebAssembly byte buffer.
/// * `val` - Unsigned 32-bit integer to encode.
pub(super) fn push_uleb32(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = u8::try_from(val & 0x7F).unwrap_or(0);
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

/// Appends a signed 32-bit LEB128 integer (`i32.const` operand) to `out`.
///
/// # Arguments
///
/// * `out` - Destination WebAssembly byte buffer.
/// * `val` - Signed 32-bit integer to encode.
pub(super) fn push_sleb32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let byte = u8::try_from(val & 0x7F).unwrap_or(0);
        val >>= 7;
        let sign_bit = (byte & 0x40) != 0;
        let done = (val == 0 && !sign_bit) || (val == -1 && sign_bit);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

/// Appends a length-prefixed UTF-8 WebAssembly name to `out`.
///
/// # Arguments
///
/// * `out` - Destination WebAssembly byte buffer.
/// * `name` - UTF-8 identifier string.
pub(super) fn push_wasm_name(out: &mut Vec<u8>, name: &str) {
    push_uleb32(out, u32::try_from(name.len()).unwrap_or(0));
    out.extend_from_slice(name.as_bytes());
}

/// Appends a length-prefixed WebAssembly `Code` function body entry to `code_sec`.
///
/// # Arguments
///
/// * `code_sec` - Destination `Code` section buffer.
/// * `body` - Encoded locals + bytecode ending in `0x0B`.
pub(super) fn push_wasm_func_body(code_sec: &mut Vec<u8>, body: &[u8]) {
    push_uleb32(code_sec, u32::try_from(body.len()).unwrap_or(0));
    code_sec.extend_from_slice(body);
}

/// Appends a complete `(section_id, uleb32_len, payload)` WebAssembly section to `wasm`.
///
/// # Arguments
///
/// * `wasm` - Destination `.wasm` module buffer.
/// * `section_id` - Core WebAssembly section ID (`0..=12`).
/// * `payload` - Raw section payload bytes.
pub(super) fn push_wasm_section(wasm: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
    wasm.push(section_id);
    push_uleb32(wasm, u32::try_from(payload.len()).unwrap_or(0));
    wasm.extend_from_slice(payload);
}
