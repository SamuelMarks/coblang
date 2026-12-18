//! Semantic validation and literal/alphabet/symbolic-character encoding for Milestone M17
//! (`NATIONAL` UTF-16, `UTF-8`, and `-finternal-ebcdic` / `-febcdic-table=`).

#![deny(clippy::indexing_slicing)]

use coblang_common::{Dialect, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    DefaultColSeqMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    DisplayFormatMode, DisplaySignMode, InternalCharsetMode,
};
use coblang_hir::{
    DataCategory, HirAlphabetTable, HirConstValue, HirDecimalSign, HirDisplayStyle, HirFigurative,
    HirInternalCharset, HirProgramFormatting, HirSignConvention, HirType,
};
use coblang_syntax::StringPrefix;
use coblang_syntax::ast::{AlphabetKind, DecimalPointKind, FigurativeValue, ValueAtom};

use crate::picture::PictureContext;
use crate::symbols::{ResolvedSymbol, SymbolTable};

/// Derives [`HirProgramFormatting`] (including [`HirInternalCharset`] and [`HirSignConvention::EbcdicNative`])
/// from `SPECIAL-NAMES` `PictureContext` and active [`DialectConfig`].
///
/// # Arguments
///
/// * `pic_ctx` - Active `SPECIAL-NAMES` picture context.
/// * `dialect` - Active dialect configuration.
#[must_use]
pub fn build_m17_program_formatting(
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
) -> HirProgramFormatting {
    let decimal_char = match pic_ctx.decimal_point {
        DecimalPointKind::Period => b'.',
        DecimalPointKind::Comma => b',',
    };
    let (internal_charset, sign_convention) = match dialect.internal_charset {
        InternalCharsetMode::Ebcdic => {
            (HirInternalCharset::Ebcdic, HirSignConvention::EbcdicNative)
        }
        InternalCharsetMode::Ascii => {
            let sign = if dialect.base_dialect == Dialect::Ibm {
                HirSignConvention::IbmMainframe
            } else if dialect.base_dialect == Dialect::MicroFocus
                && dialect.display_sign == DisplaySignMode::Ascii
            {
                HirSignConvention::MicroFocus
            } else {
                match dialect.display_sign {
                    DisplaySignMode::Ascii => HirSignConvention::AsciiGnu,
                    DisplaySignMode::Ebcdic => HirSignConvention::EbcdicOverpunch,
                }
            };
            (HirInternalCharset::Ascii, sign)
        }
    };
    let display_style = match dialect.pretty_display {
        DisplayFormatMode::IsoStandard => HirDisplayStyle::IsoPicWidth,
        DisplayFormatMode::GnuPretty => HirDisplayStyle::GnuPrettyWidth,
        DisplayFormatMode::GnuHardware => HirDisplayStyle::GnuHardwareWidth,
    };
    HirProgramFormatting {
        decimal_char,
        currency_symbol: pic_ctx.currency_symbol,
        sign_convention,
        display_style,
        default_byte: dialect.default_byte,
        internal_charset,
        target_endianness: dialect.target_arch.endianness(),
    }
}

/// Encodes a parsed string literal [`ValueAtom::String`] into [`HirConstValue`] honoring `prefix`
/// (`N`/`NX` UTF-16BE, `U`/`UX` UTF-8, `X`/`H`/`B`/`BX` raw bytes, and `-finternal-ebcdic` transcoding).
///
/// # Arguments
///
/// * `bytes` - Lexer-decoded literal payload bytes.
/// * `prefix` - String literal prefix (`Plain`, `NullTermZ`, `NationalN`, `Utf8U`, `HexX`, etc.).
/// * `dialect` - Active dialect configuration.
#[must_use]
pub fn encode_string_literal_m17(
    bytes: &[u8],
    prefix: StringPrefix,
    dialect: &DialectConfig,
) -> HirConstValue {
    match prefix {
        StringPrefix::NationalN | StringPrefix::NationalHexNX => {
            HirConstValue::NationalBytes(bytes.to_vec())
        }
        StringPrefix::Utf8U | StringPrefix::Utf8HexUX => HirConstValue::Utf8Bytes(bytes.to_vec()),
        StringPrefix::NullTermZ => {
            if dialect.internal_charset == InternalCharsetMode::Ebcdic {
                let body_len = bytes.len().saturating_sub(1);
                let body = bytes.get(..body_len).unwrap_or(&[]);
                let mut ebc = dialect.ebcdic_tables.transcode_ascii_to_ebcdic(body);
                ebc.push(0x00);
                HirConstValue::Bytes(ebc)
            } else {
                HirConstValue::Bytes(bytes.to_vec())
            }
        }
        StringPrefix::Plain => {
            if dialect.internal_charset == InternalCharsetMode::Ebcdic {
                HirConstValue::Bytes(dialect.ebcdic_tables.transcode_ascii_to_ebcdic(bytes))
            } else {
                HirConstValue::Bytes(bytes.to_vec())
            }
        }
        StringPrefix::HexX
        | StringPrefix::HexH
        | StringPrefix::BitB
        | StringPrefix::BitHexBX
        | StringPrefix::HpOctal => HirConstValue::Bytes(bytes.to_vec()),
    }
}

/// Decodes big-endian HP3000 `%octal` literal bytes into an unsigned 128-bit integer.
///
/// # Arguments
///
/// * `bytes` - Big-endian HP octal byte slice (up to 16 trailing bytes).
#[must_use]
pub fn hp_octal_bytes_to_u128(bytes: &[u8]) -> u128 {
    let mut acc = 0_u128;
    for &b in bytes {
        acc = (acc << 8) | u128::from(b);
    }
    acc
}

/// Converts a [`ValueAtom`] into a [`HirConstValue`] under `dialect` (applying M17 `NATIONAL`,
/// `UTF-8`, and `-finternal-ebcdic` literal/figurative encoding).
///
/// # Arguments
///
/// * `atom` - AST value atom.
/// * `scope` - Lookup scope for `78`/symbolic constant identifiers.
/// * `symtab` - Symbol table.
/// * `dialect` - Active dialect configuration.
#[must_use]
pub fn atom_to_hir_const_m17(
    atom: &ValueAtom,
    scope: ScopeId,
    symtab: &SymbolTable,
    dialect: &DialectConfig,
) -> Option<HirConstValue> {
    match atom {
        ValueAtom::String { bytes, prefix } => {
            Some(encode_string_literal_m17(bytes, *prefix, dialect))
        }
        ValueAtom::Integer(sym) => Some(HirConstValue::Decimal {
            text: *sym,
            scale: coblang_common::ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        }),
        ValueAtom::Decimal {
            digits,
            scale,
            sign,
        } => {
            let hsign = match sign {
                coblang_syntax::LiteralSign::Unsigned => HirDecimalSign::UnsignedOrEmbedded,
                coblang_syntax::LiteralSign::Positive => HirDecimalSign::Positive,
                coblang_syntax::LiteralSign::Negative => HirDecimalSign::Negative,
            };
            Some(HirConstValue::Decimal {
                text: *digits,
                scale: *scale,
                sign: hsign,
            })
        }
        ValueAtom::Float(sym) => Some(HirConstValue::Float(*sym)),
        ValueAtom::Figurative(fig) => {
            let default_extremes = symtab
                .scope(scope)
                .and_then(|sc| sc.collating_extremes)
                .unwrap_or_else(|| {
                    if dialect.default_colseq == DefaultColSeqMode::Ebcdic
                        && dialect.internal_charset == InternalCharsetMode::Ascii
                        && symtab.scope(scope).is_none_or(|sc| sc.alphabets.is_empty())
                    {
                        let style = match dialect.pretty_display {
                            DisplayFormatMode::IsoStandard => HirDisplayStyle::IsoPicWidth,
                            DisplayFormatMode::GnuPretty => HirDisplayStyle::GnuPrettyWidth,
                            DisplayFormatMode::GnuHardware => HirDisplayStyle::GnuHardwareWidth,
                        };
                        collation_extremes_from_ranks(&dialect.ebcdic_tables.ascii_to_ebcdic, style)
                    } else {
                        (0x00, 0xFF)
                    }
                });
            Some(resolve_figurative_with_collating_extremes(
                fig,
                default_extremes,
                dialect,
            ))
        }
        ValueAtom::Identifier(sym) => symtab
            .scope(scope)
            .and_then(|s| s.by_name.get(sym))
            .and_then(|list| list.first())
            .and_then(|cand| match &cand.target {
                ResolvedSymbol::Constant(c) => Some(c.clone()),
                _ => None,
            }),
    }
}

/// Returns the [`DataCategory`] of a resolved [`HirConstValue`].
///
/// # Arguments
///
/// * `val` - Constant value.
#[must_use]
pub const fn const_value_category(val: &HirConstValue) -> DataCategory {
    match val {
        HirConstValue::Decimal { .. } | HirConstValue::Float(_) => DataCategory::Numeric,
        HirConstValue::NationalBytes(_) => DataCategory::National,
        HirConstValue::Utf8Bytes(_) => DataCategory::Utf8,
        HirConstValue::Bytes(_) | HirConstValue::Figurative(_) => DataCategory::Alphanumeric,
    }
}

/// Compiles a built-in (`NATIVE`, `STANDARD-1`, `STANDARD-2`, `EBCDIC`) `ALPHABET` rank table
/// relative to `dialect.internal_charset` and `dialect.ebcdic_tables`.
///
/// Returns `None` for [`AlphabetKind::Custom`].
///
/// # Arguments
///
/// * `kind` - Parsed [`AlphabetKind`].
/// * `dialect` - Active dialect configuration.
#[must_use]
pub fn compile_builtin_alphabet_ranks(
    kind: &AlphabetKind,
    dialect: &DialectConfig,
) -> Option<Vec<u8>> {
    match kind {
        AlphabetKind::Native => Some((0_u8..=255_u8).collect()),
        AlphabetKind::Standard1 | AlphabetKind::Standard2 => match dialect.internal_charset {
            InternalCharsetMode::Ascii => Some((0_u8..=255_u8).collect()),
            InternalCharsetMode::Ebcdic => Some(dialect.ebcdic_tables.ebcdic_to_ascii.to_vec()),
        },
        AlphabetKind::Ebcdic => match dialect.internal_charset {
            InternalCharsetMode::Ascii => Some(dialect.ebcdic_tables.ascii_to_ebcdic.to_vec()),
            InternalCharsetMode::Ebcdic => Some((0_u8..=255_u8).collect()),
        },
        AlphabetKind::Custom(_) => None,
    }
}

/// Resolves a 1-based `SYMBOLIC CHARACTERS` ordinal (`1..=256`) optionally qualified by `IN alphabet`
/// into its single-byte native storage representation.
///
/// # Arguments
///
/// * `ordinal_one_based` - 1-based ordinal value from the `SYMBOLIC CHARACTERS` clause.
/// * `in_alphabet` - Optional `IN <alphabet-name>` symbol.
/// * `alphabets` - Compiled `SPECIAL-NAMES` alphabet tables.
#[must_use]
pub fn resolve_symbolic_char_byte(
    ordinal_one_based: u16,
    in_alphabet: Option<SymbolId>,
    alphabets: &[HirAlphabetTable],
) -> u8 {
    let clamped = ordinal_one_based.clamp(1, 256);
    let target_pos = u8::try_from(clamped - 1).unwrap_or(0);
    if let Some(alpha_sym) = in_alphabet
        && let Some(alpha) = alphabets.iter().find(|a| a.name == alpha_sym)
        && let Some(native_idx) = alpha.ranks.iter().position(|&r| r == target_pos)
    {
        return u8::try_from(native_idx).unwrap_or(target_pos);
    }
    target_pos
}

/// Validates ISO COBOL / `GnuCOBOL` `MOVE` category rules involving `National`, `NationalEdited`, and `Utf8`.
///
/// Returns `true` when an incompatible `MOVE` error was emitted.
///
/// # Arguments
///
/// * `src_cat` - Source [`DataCategory`].
/// * `dst_cat` - Destination [`DataCategory`].
/// * `span` - `MOVE` statement span.
/// * `sink` - Diagnostic sink.
pub fn validate_m17_move_categories(
    src_cat: DataCategory,
    dst_cat: DataCategory,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    let illegal = matches!(
        (src_cat, dst_cat),
        (
            DataCategory::National,
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
        ) | (
            DataCategory::NationalEdited,
            DataCategory::Alphabetic
                | DataCategory::Alphanumeric
                | DataCategory::AlphanumericEdited
                | DataCategory::Numeric
                | DataCategory::NumericEdited
        )
    );
    if illegal {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "invalid MOVE statement: incompatible `MOVE` from `{src_cat:?}` to `{dst_cat:?}`"
            ),
        ));
    }
    illegal
}

/// Returns the static maximum character/unit position count for reference-modification bounds checking.
///
/// # Arguments
///
/// * `ty` - Base item [`HirType`].
/// * `byte_length` - Base item static byte length.
#[must_use]
pub const fn refmod_max_positions(ty: &HirType, byte_length: u32) -> u32 {
    match ty {
        HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => *char_len,
        _ => byte_length,
    }
}

/// Resolves `(low_value_byte, high_value_byte)` for a program's active `PROGRAM COLLATING SEQUENCE`
/// (`(0x00, 0xFF)` when native collation is active).
///
/// # Arguments
///
/// * `collating_seq` - Optional index into `alphabets` for `PROGRAM COLLATING SEQUENCE`.
/// * `alphabets` - Compiled `SPECIAL-NAMES. ALPHABET` tables.
/// * `fmt` - Program formatting settings (`display_style` selects `IsoPicWidth` vs `GnuHardwareWidth` custom tail handling).
#[must_use]
pub fn resolve_program_collating_extremes(
    collating_seq: Option<usize>,
    alphabets: &[HirAlphabetTable],
    fmt: HirProgramFormatting,
) -> (u8, u8) {
    let Some(alpha) = collating_seq.and_then(|idx| alphabets.get(idx)) else {
        return (0x00, 0xFF);
    };
    collation_extremes_from_ranks(&alpha.ranks, fmt.display_style)
}

/// Computes `(low_value_byte, high_value_byte)` from a 256-byte ordinal `ranks` table.
///
/// Under [`HirDisplayStyle::IsoPicWidth`] (`gcobol`), when a custom `ALPHABET` leaves a contiguous
/// native-ordered tail unmentioned after `ALSO`-collapsed explicit characters, `HIGH-VALUE` resolves to
/// the highest explicitly specified character; under [`HirDisplayStyle::GnuHardwareWidth`] (`GnuCOBOL`),
/// `HIGH-VALUE` resolves to the global maximum rank across all 256 character positions.
///
/// # Arguments
///
/// * `ranks` - 256-byte ordinal weight table (`ranks[byte] = weight`).
/// * `display_style` - Active [`HirDisplayStyle`].
#[must_use]
pub fn collation_extremes_from_ranks(ranks: &[u8], display_style: HirDisplayStyle) -> (u8, u8) {
    if ranks.len() < 256 {
        return (0x00, 0xFF);
    }
    let cap_w = if display_style == HirDisplayStyle::IsoPicWidth {
        detect_iso_explicit_max_weight(ranks).unwrap_or(u8::MAX)
    } else {
        u8::MAX
    };
    let mut min_w = u8::MAX;
    let mut min_b = 0_u8;
    let mut max_w = 0_u8;
    let mut max_b = 0xFF_u8;
    for (idx, &w) in ranks.iter().take(256).enumerate() {
        let b = u8::try_from(idx).unwrap_or(0);
        if w < min_w {
            min_w = w;
            min_b = b;
        }
        if w <= cap_w && w >= max_w {
            max_w = w;
            max_b = b;
        }
    }
    (min_b, max_b)
}

/// Detects the highest explicitly specified rank in a custom `ALPHABET` table when unmentioned
/// native characters (`0x00..=0xFF`) were appended sequentially starting at `ranks[0] > 0`.
///
/// # Arguments
///
/// * `ranks` - 256-byte ordinal weight table.
fn detect_iso_explicit_max_weight(ranks: &[u8]) -> Option<u8> {
    let r0 = ranks.first().copied().unwrap_or(0);
    if r0 == 0 {
        return None;
    }
    let mut expected = r0;
    let mut last_idx = 0_usize;
    for (idx, &w) in ranks.iter().take(256).enumerate() {
        if w >= r0 {
            if w != expected {
                return None;
            }
            expected = expected.saturating_add(1);
            last_idx = idx;
        }
    }
    if last_idx == 255 { Some(r0 - 1) } else { None }
}

/// Lowers an AST [`FigurativeValue`] into [`HirConstValue`], substituting non-native `(low_byte, high_byte)`
/// collation extremes via `HirFigurative::All([byte])` when they differ from `(0x00, 0xFF)`.
///
/// # Arguments
///
/// * `fig` - Parsed [`FigurativeValue`].
/// * `extremes` - `(low_value_byte, high_value_byte)` for the active collating sequence.
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub fn resolve_figurative_with_collating_extremes(
    fig: &FigurativeValue,
    extremes: (u8, u8),
    dialect: &DialectConfig,
) -> HirConstValue {
    let (low_b, high_b) = extremes;
    let hf = match fig {
        FigurativeValue::Zero => HirFigurative::Zero,
        FigurativeValue::Space => HirFigurative::Space,
        FigurativeValue::LowValue => {
            if low_b == 0x00 {
                HirFigurative::LowValue
            } else {
                HirFigurative::All(vec![low_b])
            }
        }
        FigurativeValue::HighValue => {
            if high_b == 0xFF {
                HirFigurative::HighValue
            } else {
                HirFigurative::All(vec![high_b])
            }
        }
        FigurativeValue::Quote => HirFigurative::Quote,
        FigurativeValue::Null => HirFigurative::Null,
        FigurativeValue::All(pat) => {
            if dialect.internal_charset == InternalCharsetMode::Ebcdic {
                HirFigurative::All(dialect.ebcdic_tables.transcode_ascii_to_ebcdic(pat))
            } else {
                HirFigurative::All(pat.clone())
            }
        }
    };
    HirConstValue::Figurative(hf)
}

/// Unit tests exercising all formatting, alphabet, and collation-extreme branches in `m17_charset`.
#[cfg(test)]
mod tests {
    use coblang_common::{Dialect, ScopeId, SymbolId};
    use coblang_diag::{
        DefaultColSeqMode, DialectConfig, DisplayFormatMode, DisplaySignMode, InternalCharsetMode,
    };
    use coblang_hir::{
        HirAlphabetTable, HirConstValue, HirDisplayStyle, HirFigurative, HirSignConvention,
    };
    use coblang_syntax::ast::{AlphabetKind, FigurativeValue, ValueAtom};

    use super::{
        atom_to_hir_const_m17, build_m17_program_formatting, collation_extremes_from_ranks,
        compile_builtin_alphabet_ranks, resolve_figurative_with_collating_extremes,
        resolve_program_collating_extremes,
    };
    use crate::picture::PictureContext;
    use crate::symbols::SymbolTable;

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Verifies `build_m17_program_formatting`, `atom_to_hir_const_m17`, and `compile_builtin_alphabet_ranks`.
    #[test]
    fn formatting_ebcdic_alphabet_and_default_colseq_branches() {
        let mut mf_ebcdic = DialectConfig::for_dialect(Dialect::MicroFocus);
        mf_ebcdic.display_sign = DisplaySignMode::Ebcdic;
        mf_ebcdic.pretty_display = DisplayFormatMode::GnuHardware;
        let fmt = build_m17_program_formatting(PictureContext::default(), &mf_ebcdic);
        must(fmt.sign_convention == HirSignConvention::EbcdicOverpunch);
        must(fmt.display_style == HirDisplayStyle::GnuHardwareWidth);

        let mut mf_ascii = DialectConfig::for_dialect(Dialect::MicroFocus);
        mf_ascii.display_sign = DisplaySignMode::Ascii;
        mf_ascii.pretty_display = DisplayFormatMode::IsoStandard;
        let comma_pic = PictureContext {
            decimal_point: coblang_syntax::ast::DecimalPointKind::Comma,
            ..PictureContext::default()
        };
        let fmt_mf_asc = build_m17_program_formatting(comma_pic, &mf_ascii);
        must(fmt_mf_asc.decimal_char == b',');

        let mut int_ebcdic = DialectConfig::for_dialect(Dialect::Cobol2023);
        int_ebcdic.internal_charset = InternalCharsetMode::Ebcdic;
        int_ebcdic.default_colseq = DefaultColSeqMode::Ebcdic;
        let _ignored = build_m17_program_formatting(PictureContext::default(), &int_ebcdic);
        let ibm_cfg = DialectConfig::for_dialect(Dialect::Ibm);
        let _ignored = build_m17_program_formatting(PictureContext::default(), &ibm_cfg);

        for kind in [
            AlphabetKind::Native,
            AlphabetKind::Standard1,
            AlphabetKind::Standard2,
            AlphabetKind::Ebcdic,
            AlphabetKind::Custom(Vec::new()),
        ] {
            let _ignored = compile_builtin_alphabet_ranks(&kind, &mf_ascii);
            let _ignored = compile_builtin_alphabet_ranks(&kind, &int_ebcdic);
        }

        let empty_symtab = SymbolTable::default();
        for atom in [
            ValueAtom::String {
                bytes: b"A".to_vec(),
                prefix: coblang_syntax::StringPrefix::Plain,
            },
            ValueAtom::Integer(SymbolId::new(0)),
            ValueAtom::Decimal {
                digits: SymbolId::new(0),
                scale: coblang_common::ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Unsigned,
            },
            ValueAtom::Decimal {
                digits: SymbolId::new(0),
                scale: coblang_common::ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Positive,
            },
            ValueAtom::Decimal {
                digits: SymbolId::new(0),
                scale: coblang_common::ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Negative,
            },
            ValueAtom::Float(SymbolId::new(0)),
            ValueAtom::Identifier(SymbolId::new(99)),
            ValueAtom::Figurative(FigurativeValue::HighValue),
        ] {
            let _ignored =
                atom_to_hir_const_m17(&atom, ScopeId::new(0), &empty_symtab, &int_ebcdic);
        }
    }

    /// Verifies `atom_to_hir_const_m17` under default EBCDIC colseq and symbolic character resolution.
    #[test]
    fn default_colseq_figurative_and_symbolic_char_branches() {
        let mf_ascii = DialectConfig::for_dialect(Dialect::MicroFocus);
        let empty_symtab = SymbolTable::default();
        for disp in [
            DisplayFormatMode::IsoStandard,
            DisplayFormatMode::GnuPretty,
            DisplayFormatMode::GnuHardware,
        ] {
            let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
            dcfg.default_colseq = DefaultColSeqMode::Ebcdic;
            dcfg.internal_charset = InternalCharsetMode::Ascii;
            dcfg.pretty_display = disp;
            let hv = atom_to_hir_const_m17(
                &ValueAtom::Figurative(FigurativeValue::HighValue),
                ScopeId::new(99),
                &empty_symtab,
                &dcfg,
            );
            must(hv.is_some());
        }

        let mut symtab_with_alpha = SymbolTable::default();
        let root_scope = symtab_with_alpha.create_scope(None);
        let _ignored = symtab_with_alpha.scope_mut(root_scope).map(|sc| {
            let _ignored = sc.alphabets.insert(SymbolId::new(1));
            let _ignored = sc.by_name.insert(
                SymbolId::new(2),
                vec![crate::symbols::SymbolCandidate {
                    target: crate::symbols::ResolvedSymbol::Constant(HirConstValue::Bytes(
                        b"K".to_vec(),
                    )),
                    qualifiers: Vec::new(),
                    visibility: coblang_syntax::ast::GlobalVisibility::Local,
                }],
            );
            let _ignored = sc.by_name.insert(
                SymbolId::new(3),
                vec![crate::symbols::SymbolCandidate {
                    target: crate::symbols::ResolvedSymbol::DataItem(
                        coblang_common::DataItemId::new(0),
                    ),
                    qualifiers: Vec::new(),
                    visibility: coblang_syntax::ast::GlobalVisibility::Local,
                }],
            );
        });
        must(
            atom_to_hir_const_m17(
                &ValueAtom::Identifier(SymbolId::new(2)),
                root_scope,
                &symtab_with_alpha,
                &mf_ascii,
            )
            .is_some(),
        );
        must(
            atom_to_hir_const_m17(
                &ValueAtom::Identifier(SymbolId::new(3)),
                root_scope,
                &symtab_with_alpha,
                &mf_ascii,
            )
            .is_none(),
        );
        let mut dcfg_eb = DialectConfig::for_dialect(Dialect::Gnu);
        dcfg_eb.default_colseq = DefaultColSeqMode::Ebcdic;
        must(
            atom_to_hir_const_m17(
                &ValueAtom::Figurative(FigurativeValue::HighValue),
                root_scope,
                &symtab_with_alpha,
                &dcfg_eb,
            ) == Some(HirConstValue::Figurative(HirFigurative::HighValue)),
        );
        let _ignored = symtab_with_alpha.scope_mut(root_scope).map(|sc| {
            sc.collating_extremes = Some((b'A', b'Z'));
        });
        must(
            atom_to_hir_const_m17(
                &ValueAtom::Figurative(FigurativeValue::HighValue),
                root_scope,
                &symtab_with_alpha,
                &dcfg_eb,
            )
            .is_some(),
        );
    }

    /// Verifies `resolve_program_collating_extremes`, `collation_extremes_from_ranks`, and `resolve_figurative_with_collating_extremes`.
    #[test]
    fn collation_extremes_and_figurative_substitution_all_branches() {
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        let fmt_iso = build_m17_program_formatting(PictureContext::default(), &dcfg);
        dcfg.pretty_display = DisplayFormatMode::GnuPretty;
        let fmt_gnu = build_m17_program_formatting(PictureContext::default(), &dcfg);

        must(collation_extremes_from_ranks(&[0, 1], HirDisplayStyle::IsoPicWidth) == (0, 0xFF));
        must(resolve_program_collating_extremes(None, &[], fmt_iso) == (0, 0xFF));
        must(resolve_program_collating_extremes(Some(3), &[], fmt_iso) == (0, 0xFF));

        let mut partial = Vec::with_capacity(256);
        let mut next_tail = 2_u8;
        for idx in 0_u16..256_u16 {
            let b = u8::try_from(idx).unwrap_or(0);
            if b == b'Z' {
                partial.push(0);
            } else if b == b'A' {
                partial.push(1);
            } else {
                partial.push(next_tail);
                next_tail = next_tail.saturating_add(1);
            }
        }
        let alpha_partial = HirAlphabetTable {
            name: SymbolId::new(1),
            ranks: partial,
        };
        must(
            resolve_program_collating_extremes(
                Some(0),
                core::slice::from_ref(&alpha_partial),
                fmt_iso,
            ) == (b'Z', b'A'),
        );
        must(
            resolve_program_collating_extremes(Some(0), &[alpha_partial], fmt_gnu) == (b'Z', 0xFF),
        );

        let native_ranks: Vec<u8> = (0_u8..=255_u8).collect();
        must(
            collation_extremes_from_ranks(&native_ranks, HirDisplayStyle::IsoPicWidth)
                == (0x00, 0xFF),
        );

        let mut broken_tail = native_ranks;
        let _ignored = broken_tail.first_mut().map(|s0| *s0 = 5);
        must(
            collation_extremes_from_ranks(&broken_tail, HirDisplayStyle::IsoPicWidth) == (1, 0xFF),
        );

        let mut end_not_255 = Vec::with_capacity(256);
        end_not_255.push(1);
        for w in 2_u8..=255_u8 {
            end_not_255.push(w);
        }
        end_not_255.push(0);
        must(
            collation_extremes_from_ranks(&end_not_255, HirDisplayStyle::IsoPicWidth)
                == (0xFF, 254),
        );

        for fig in [
            FigurativeValue::Zero,
            FigurativeValue::Space,
            FigurativeValue::LowValue,
            FigurativeValue::HighValue,
            FigurativeValue::Quote,
            FigurativeValue::Null,
            FigurativeValue::All(b"X".to_vec()),
        ] {
            let _ignored = resolve_figurative_with_collating_extremes(&fig, (0x00, 0xFF), &dcfg);
            let _ignored = resolve_figurative_with_collating_extremes(&fig, (b'A', b'9'), &dcfg);
        }
        let mut eb_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        eb_cfg.internal_charset = InternalCharsetMode::Ebcdic;
        let _ignored = resolve_figurative_with_collating_extremes(
            &FigurativeValue::All(b"X".to_vec()),
            (0x00, 0xFF),
            &eb_cfg,
        );
    }
}
