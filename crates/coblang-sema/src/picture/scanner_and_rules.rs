//! Cohesive `scanner_and_rules` submodule for `picture`.

use super::usage_and_bytecode::{
    clamp_digits, comp_x_alpha_digit_capacity, compile_cobol60_pictureless_spec,
    compute_binary_byte_width, compute_comp_x_numeric_byte_width,
    cross_check_cobol61_clauses_with_picture, dialect_binary_endian, expand_picture_repetitions,
    finalize_parsed_picture, fixed_bin_int, scan_single_pic_char, usage_forbids_picture,
    validate_numeric_edited_ops,
};
use super::{
    CompXUsageVariant, CurrencySymbolEntry, ElementaryClauses, MAX_EXPANDED_PICTURE_LEN,
    PIC_NUM_EDIT, PIC_SIGN, ParsedPicture, PicCharEnv, PicScanState, PicVariableLength,
    PictureContext, PictureFlavor, map_sign_clause,
};
use coblang_common::{Dialect, DigitCount, ScaleFactor, SourceSpan, TargetDataModel};
use coblang_diag::{
    BinarySizePolicy, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, DisplayFormatMode,
    SymbolInterner, TruncationMode, WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, FloatBinaryWidth, FloatDecimalWidth, HirType,
    JustifiedSpec, NumericSignSpec, PicEditOp, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, Cobol60ElementarySpec, DecimalPointKind, JustificationMode, SignClause,
    SpecialNamesParagraph, UsageKind,
};

impl Default for CurrencySymbolEntry {
    /// Returns the default `'$'` -> `"$"` single-byte currency entry.
    fn default() -> Self {
        let mut sign_bytes = [0_u8; 23];
        let [first, ..] = &mut sign_bytes;
        *first = b'$';
        Self {
            pic_symbol: '$',
            sign_bytes,
            sign_len: 1,
        }
    }
}

impl CurrencySymbolEntry {
    /// Constructs a [`CurrencySymbolEntry`] from a `PICTURE` symbol and displayed currency string.
    ///
    /// # Arguments
    ///
    /// * `pic_symbol` - Single-character `PICTURE` symbol.
    /// * `sign_str` - Displayed currency string (clamped to 23 bytes).
    #[must_use]
    pub fn from_symbol_and_str(pic_symbol: char, sign_str: &str) -> Self {
        let mut sign_bytes = [0_u8; 23];
        let raw = sign_str.as_bytes();
        let copy_n = raw.len().min(sign_bytes.len());
        for (dst, &src) in sign_bytes.iter_mut().zip(raw.iter()) {
            *dst = src;
        }
        let sign_len = if copy_n == 0 {
            let [first, ..] = &mut sign_bytes;
            *first = u8::try_from(u32::from(pic_symbol)).unwrap_or(b'$');
            1
        } else {
            u8::try_from(copy_n).unwrap_or(1)
        };
        Self {
            pic_symbol,
            sign_bytes,
            sign_len,
        }
    }

    /// Returns the active displayed currency string bytes.
    #[must_use]
    pub fn active_bytes(&self) -> &[u8] {
        self.sign_bytes
            .get(..usize::from(self.sign_len))
            .unwrap_or(&[])
    }
}

impl Default for PictureContext {
    /// Returns standard `'.'` decimal-point and `'$'` currency symbol context.
    fn default() -> Self {
        Self {
            decimal_point: DecimalPointKind::Period,
            currency_symbol: '$',
            currencies: [CurrencySymbolEntry::default(); 8],
            currency_count: 0,
        }
    }
}

impl PictureContext {
    /// Builds a [`PictureContext`] from an AST [`SpecialNamesParagraph`].
    ///
    /// # Arguments
    ///
    /// * `sn` - Parsed `SPECIAL-NAMES` paragraph.
    /// * `interner` - Shared [`SymbolInterner`].
    #[must_use]
    pub fn from_special_names(sn: &SpecialNamesParagraph, interner: &SymbolInterner) -> Self {
        let mut currencies = [CurrencySymbolEntry::default(); 8];
        let mut currency_count = 0_u8;
        for cs in &sn.currency_signs {
            let Ok(sign_str) = interner.resolve_original(cs.sign_literal) else {
                continue;
            };
            let pic_opt = cs.picture_symbol.map_or_else(
                || {
                    (sign_str.chars().count() == 1)
                        .then(|| sign_str.chars().next())
                        .flatten()
                },
                |ps| {
                    interner
                        .resolve_original(ps)
                        .ok()
                        .and_then(|s| s.chars().next())
                },
            );
            let Some(pic_ch) = pic_opt else {
                continue;
            };
            if let Some(slot) = currencies.get_mut(usize::from(currency_count)) {
                *slot = CurrencySymbolEntry::from_symbol_and_str(pic_ch, sign_str);
                currency_count += 1;
            }
        }
        let currency_symbol = if currency_count > 0 {
            currencies.first().map_or('$', |e| e.pic_symbol)
        } else {
            sn.currency_signs
                .first()
                .and_then(|cs| cs.picture_symbol.or(Some(cs.sign_literal)))
                .and_then(|sym| interner.resolve_original(sym).ok())
                .and_then(|s| s.chars().next())
                .unwrap_or('$')
        };
        Self {
            decimal_point: sn.decimal_point,
            currency_symbol,
            currencies,
            currency_count,
        }
    }

    /// Resolves `raw_ch` against declared multi-currency entries (or `currency_symbol` when `currency_count == 0`).
    ///
    /// # Arguments
    ///
    /// * `raw_ch` - Raw character from an expanded `PICTURE` string.
    #[must_use]
    pub fn lookup_currency(&self, raw_ch: char) -> Option<CurrencySymbolEntry> {
        if self.currency_count > 0 {
            let slice = self
                .currencies
                .get(..usize::from(self.currency_count))
                .unwrap_or(&[]);
            if let Some(&exact) = slice.iter().find(|e| e.pic_symbol == raw_ch) {
                return Some(exact);
            }
            return slice
                .iter()
                .find(|e| e.pic_symbol.eq_ignore_ascii_case(&raw_ch))
                .copied();
        }
        if self.currency_symbol.eq_ignore_ascii_case(&raw_ch) {
            let upper = self.currency_symbol.to_ascii_uppercase();
            let mut buf = [0_u8; 4];
            let s = upper.encode_utf8(&mut buf);
            return Some(CurrencySymbolEntry::from_symbol_and_str(upper, s));
        }
        None
    }
}

/// Expands, validates, and compiles [`ElementaryClauses`] into a canonical [`HirType`].
///
/// # Arguments
///
/// * `clauses` - Bundled item clauses (`PICTURE`, `USAGE`, `SIGN`, `JUSTIFIED`, `BLANK WHEN ZERO`).
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink receiving `E0006InvalidPicture` / `E0007InvalidLayout` errors.
#[must_use]
pub fn compile_elementary_type(
    clauses: &ElementaryClauses<'_>,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    compile_elementary_type_with_cobol60(clauses, None, dialect, sink)
}

/// Expands, validates, and compiles [`ElementaryClauses`] plus optional pre-`PICTURE` `COBOL-60`/`61`
/// elementary clauses (`SIZE`, `CLASS`, `POINT LOCATION`, `SIGNED`, editing) into a canonical [`HirType`].
///
/// # Arguments
///
/// * `clauses` - Bundled item clauses (`PICTURE`, `USAGE`, `SIGN`, `JUSTIFIED`, `BLANK WHEN ZERO`).
/// * `cobol60` - Optional `COBOL-60` / `COBOL-61` elementary specification (`SIZE`, `CLASS`, `POINT`, `SIGNED`, editing).
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink receiving `E0006InvalidPicture` / `E0007InvalidLayout` errors.
#[must_use]
pub fn compile_elementary_type_with_cobol60(
    clauses: &ElementaryClauses<'_>,
    cobol60: Option<&Cobol60ElementarySpec>,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    let Some((pic_str, pic_span)) = clauses.raw_pic else {
        if let Some(c60) = cobol60 {
            return compile_cobol60_pictureless_spec(c60, clauses, dialect, sink);
        }
        return resolve_pictureless_usage(clauses.usage, clauses.entry_span, dialect, sink);
    };

    if let Some(u) = clauses.usage
        && usage_forbids_picture(u)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(pic_span),
            format!("PICTURE clause is not permitted with `USAGE {u:?}`"),
        ));
    }

    let mut parsed = try_parse_large_vendor_picture(pic_str)
        .unwrap_or_else(|| parse_picture_string(pic_str, pic_span, clauses.pic_ctx, dialect, sink));
    if let Some(c60) = cobol60 {
        cross_check_cobol61_clauses_with_picture(c60, &mut parsed, pic_span, sink);
    }
    combine_picture_and_usage(parsed, pic_span, clauses, dialect, sink)
}

/// Resolves an elementary item that has no `PICTURE` clause based on its `USAGE`.
///
/// # Arguments
///
/// * `usage` - Optional explicit or inherited [`UsageKind`].
/// * `span` - Entry span for diagnostics.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_pictureless_usage(
    usage: Option<&UsageKind>,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    let Some(u) = usage else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from(
                "elementary data item requires a `PICTURE` or computational `USAGE` clause",
            ),
        ));
        return HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        };
    };
    match u {
        UsageKind::FloatShort => HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        UsageKind::FloatLong => HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        UsageKind::FloatExtended => HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        UsageKind::FloatDecimal16 => HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        },
        UsageKind::FloatDecimal34 => HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
        UsageKind::Index => HirType::Index,
        UsageKind::Pointer | UsageKind::AsyncHandle => HirType::Pointer,
        UsageKind::ProgramPointer | UsageKind::FunctionPointer => HirType::ProgramPointer,
        UsageKind::ObjectReference(cls) => HirType::ObjectRef { class_sym: *cls },
        UsageKind::BinaryCharSigned => {
            fixed_bin_int(1, 3, Signedness::Signed, BinaryEndianness::Native)
        }
        UsageKind::BinaryCharUnsigned => {
            fixed_bin_int(1, 3, Signedness::Unsigned, BinaryEndianness::Native)
        }
        UsageKind::BinaryShortSigned => {
            fixed_bin_int(2, 5, Signedness::Signed, BinaryEndianness::Native)
        }
        UsageKind::BinaryShortUnsigned => {
            fixed_bin_int(2, 5, Signedness::Unsigned, BinaryEndianness::Native)
        }
        UsageKind::BinaryLongSigned => {
            fixed_bin_int(4, 10, Signedness::Signed, BinaryEndianness::Native)
        }
        UsageKind::BinaryLongUnsigned => {
            fixed_bin_int(4, 10, Signedness::Unsigned, BinaryEndianness::Native)
        }
        UsageKind::BinaryDoubleSigned => fixed_bin_int(
            8,
            fixed_64bit_digits(dialect),
            Signedness::Signed,
            BinaryEndianness::Native,
        ),
        UsageKind::BinaryDoubleUnsigned => fixed_bin_int(
            8,
            fixed_64bit_digits(dialect),
            Signedness::Unsigned,
            BinaryEndianness::Native,
        ),
        UsageKind::BinaryCLongSigned => fixed_c_long_int(Signedness::Signed, dialect),
        UsageKind::BinaryCLongUnsigned => fixed_c_long_int(Signedness::Unsigned, dialect),
        _ => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("`USAGE {u:?}` requires a `PICTURE` clause"),
            ));
            HirType::Alphanumeric {
                byte_len: 1,
                justified: JustifiedSpec::Left,
            }
        }
    }
}

/// Returns the decimal digit display capacity (`19` vs `20`) for a 64-bit pictureless integer.
///
/// # Arguments
///
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub(super) const fn fixed_64bit_digits(dialect: &DialectConfig) -> u8 {
    if matches!(dialect.pretty_display, DisplayFormatMode::IsoStandard) {
        19
    } else {
        20
    }
}

/// Constructs a pictureless platform C `long` [`HirType`] (`4` bytes under `Ilp32`/`Llp64`, `8` bytes under `Lp64`).
///
/// # Arguments
///
/// * `signed` - Signed vs unsigned C `long`.
/// * `dialect` - Active [`DialectConfig`] supplying `data_model` and `pretty_display`.
#[must_use]
pub(super) fn fixed_c_long_int(signed: Signedness, dialect: &DialectConfig) -> HirType {
    match dialect.data_model {
        TargetDataModel::Ilp32 | TargetDataModel::Llp64 => {
            fixed_bin_int(4, 10, signed, BinaryEndianness::Native)
        }
        TargetDataModel::Lp64 => fixed_bin_int(
            8,
            fixed_64bit_digits(dialect),
            signed,
            BinaryEndianness::Native,
        ),
    }
}

/// Validates `JUSTIFIED` and `SIGN` clause compatibility against a parsed [`PictureFlavor`].
///
/// # Arguments
///
/// * `parsed_kind` - Resolved [`PictureFlavor`].
/// * `justified` - Resolved [`JustifiedSpec`].
/// * `clauses` - Item clauses.
/// * `span` - `PICTURE` clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_elementary_clause_pairs(
    parsed_kind: PictureFlavor,
    justified: JustifiedSpec,
    clauses: &ElementaryClauses<'_>,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if justified == JustifiedSpec::Right
        && matches!(
            parsed_kind,
            PictureFlavor::Numeric | PictureFlavor::NumericEdited
        )
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("`JUSTIFIED` clause is not permitted on numeric or numeric-edited items"),
        ));
    }
    if clauses.sign_clause.is_some() {
        if let Some(u) = clauses.usage
            && !matches!(u, UsageKind::Display | UsageKind::National)
        {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(clauses.entry_span),
                String::from(
                    "elementary items with `SIGN` clause must be `USAGE DISPLAY` or `NATIONAL`",
                ),
            ));
        } else if parsed_kind != PictureFlavor::Numeric {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("`SIGN` clause requires `S` in numeric PICTURE"),
            ));
        }
    }
}

/// Combines a [`ParsedPicture`] with [`ElementaryClauses`] into a [`HirType`].
///
/// # Arguments
///
/// * `parsed` - Expanded [`ParsedPicture`].
/// * `span` - Span of the `PICTURE` clause.
/// * `clauses` - Item clauses.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
pub(super) fn combine_picture_and_usage(
    parsed: ParsedPicture,
    span: SourceSpan,
    clauses: &ElementaryClauses<'_>,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    let justified = match clauses.justified {
        JustificationMode::StandardLeft => JustifiedSpec::Left,
        JustificationMode::JustifiedRight => JustifiedSpec::Right,
    };
    let blank_zero = match clauses.blank_zero {
        BlankWhenZeroMode::Normal => BlankZeroSpec::RetainZero,
        BlankWhenZeroMode::BlankWhenZero => BlankZeroSpec::BlankWhenZero,
    };
    validate_elementary_clause_pairs(parsed.kind, justified, clauses, span, sink);
    if parsed.var_len != PicVariableLength::Fixed {
        validate_picture_l_rules(&parsed, clauses, span, dialect, sink);
    }

    let ty = match parsed.kind {
        PictureFlavor::Alphabetic => {
            check_char_picture_usage_compat(clauses.usage, span, sink);
            HirType::Alphabetic {
                byte_len: parsed.display_len.max(1),
                justified,
            }
        }
        PictureFlavor::Alphanumeric => resolve_alphanumeric_with_usage(
            parsed.display_len,
            clauses.usage,
            justified,
            span,
            sink,
        ),
        PictureFlavor::AlphanumericEdited => {
            check_char_picture_usage_compat(clauses.usage, span, sink);
            HirType::AlphanumericEdited {
                byte_len: parsed.display_len.max(1),
                edit_ops: parsed.ops,
            }
        }
        PictureFlavor::National => HirType::National {
            char_len: parsed.display_len.max(1),
            justified,
        },
        PictureFlavor::NationalEdited => HirType::NationalEdited {
            char_len: parsed.display_len.max(1),
            edit_ops: parsed.ops,
        },
        PictureFlavor::Utf8 => {
            let mc = parsed.display_len.max(1);
            HirType::Utf8Chars {
                max_chars: mc,
                byte_len: mc.saturating_mul(4),
            }
        }
        PictureFlavor::Bit => HirType::Bit {
            bit_len: parsed.display_len.max(1),
        },
        PictureFlavor::NumericEdited => {
            resolve_numeric_edited_type(parsed, clauses, blank_zero, span, dialect, sink)
        }
        PictureFlavor::Numeric => {
            if blank_zero == BlankZeroSpec::BlankWhenZero && parsed.signed == Signedness::Signed {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    String::from("`BLANK WHEN ZERO` is not permitted on signed `PIC S9` items"),
                ));
            }
            let digits = clamp_digits(parsed.digit_positions, dialect.max_pic_digits, span, sink);
            let scale = ScaleFactor::try_new(parsed.scale).unwrap_or(ScaleFactor::ZERO);
            resolve_numeric_storage(
                (digits, scale, parsed.signed),
                clauses,
                blank_zero,
                span,
                dialect,
                sink,
            )
        }
    };
    if dialect.base_dialect == Dialect::Gnu
        || (dialect.base_dialect == Dialect::Cobol2014
            && dialect
                .driver_flags
                .contains(coblang_diag::DriverDialectFlag::CobcFlavor))
    {
        emit_gnu_unfinished_usage_warnings(&ty, span, sink);
    }
    ty
}

/// Validates ISO 2023 `PICTURE L` dialect disposition and `USAGE DISPLAY` character constraints.
///
/// # Arguments
///
/// * `parsed` - Expanded [`ParsedPicture`].
/// * `clauses` - Item clauses.
/// * `span` - Span of the `PICTURE` clause.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
pub(super) fn validate_picture_l_rules(
    parsed: &ParsedPicture,
    clauses: &ElementaryClauses<'_>,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) {
    match dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::PictureL)
        .copied()
    {
        Some(
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete,
        ) => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(span),
                String::from("PICTURE string with 'L' character used"),
            ));
        }
        Some(
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable,
        ) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                String::from(
                    "PICTURE string with 'L' character does not conform to active dialect",
                ),
            ));
        }
        _ => {}
    }
    let valid_char_kind = matches!(
        parsed.kind,
        PictureFlavor::Alphabetic | PictureFlavor::Alphanumeric
    ) && !parsed.ops.contains(&PicEditOp::DigitSlot);
    let valid_usage = clauses.usage.is_none_or(|u| *u == UsageKind::Display);
    if parsed.var_len != PicVariableLength::LeadingL || !valid_char_kind || !valid_usage {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("only USAGE DISPLAY may specify a variable-length PICTURE"),
        ));
    }
}

/// Resolves a [`PictureFlavor::NumericEdited`] picture with `USAGE` and `BLANK WHEN ZERO` checks.
///
/// # Arguments
///
/// * `parsed` - Parsed `NumericEdited` picture specification.
/// * `clauses` - Item clauses.
/// * `blank_zero` - Resolved [`BlankZeroSpec`].
/// * `span` - `PICTURE` clause span.
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_numeric_edited_type(
    parsed: ParsedPicture,
    clauses: &ElementaryClauses<'_>,
    blank_zero: BlankZeroSpec,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    if let Some(u) = clauses.usage
        && !matches!(u, UsageKind::Display | UsageKind::National)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!("numeric-edited PICTURE requires `USAGE DISPLAY`, found `{u:?}`"),
        ));
    }
    if blank_zero == BlankZeroSpec::BlankWhenZero
        && parsed.ops.contains(&PicEditOp::ZeroSuppressAsterisk)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("cannot have `*` in PICTURE string and `BLANK WHEN ZERO`"),
        ));
    }
    let is_pure_floating_cur = parsed.ops.iter().all(|op| {
        matches!(
            op,
            PicEditOp::FloatingCurrency(_) | PicEditOp::FloatingCurrencyPrefixByte(_)
        )
    });
    let digits = if is_pure_floating_cur {
        let clamped = u8::try_from(parsed.digit_positions.clamp(1, 38)).unwrap_or(1);
        DigitCount::try_new(clamped).unwrap_or(DigitCount::ONE)
    } else {
        clamp_digits(parsed.digit_positions, dialect.max_pic_digits, span, sink)
    };
    let scale = ScaleFactor::try_new(parsed.scale).unwrap_or(ScaleFactor::ZERO);
    HirType::NumericEdited {
        byte_len: parsed.display_len.max(1),
        digits,
        scale,
        sign_capability: parsed.signed,
        edit_ops: parsed.ops,
        blank_zero,
    }
}

/// Checks that an alphabetic or alphanumeric-edited `PICTURE` is not paired with computational `USAGE`.
///
/// # Arguments
///
/// * `usage` - Optional item [`UsageKind`].
/// * `span` - `PICTURE` span.
/// * `sink` - Diagnostic sink.
pub(super) fn check_char_picture_usage_compat(
    usage: Option<&UsageKind>,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if let Some(u) = usage
        && !matches!(
            u,
            UsageKind::Display | UsageKind::National | UsageKind::Utf8
        )
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!("PICTURE clause not compatible with `USAGE {u:?}`"),
        ));
    }
}

/// Emits `GnuCOBOL` `-Wunfinished` compatibility diagnostics for `NATIONAL` and `BIT` usages under `-std=gnu`.
///
/// # Arguments
///
/// * `ty` - Resolved [`HirType`].
/// * `span` - Item `PICTURE` span.
/// * `sink` - Diagnostic sink.
pub(super) fn emit_gnu_unfinished_usage_warnings(
    ty: &HirType,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match ty {
        HirType::National { .. } | HirType::NationalEdited { .. } => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                String::from(
                    "handling of USAGE NATIONAL is unfinished; implementation is likely to be changed",
                ),
            ));
        }
        HirType::Bit { .. } => {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(span),
                String::from("`USAGE BIT` is marked unfinished under `-std=gnu`"),
            ));
        }
        _ => {}
    }
}

/// Resolves `PIC X(...)` paired with `DISPLAY`, `COMP-X`/`COMP-N`, `NATIONAL`, or `UTF-8`.
///
/// # Arguments
///
/// * `display_len` - Character/byte length.
/// * `usage` - Optional `USAGE`.
/// * `justified` - Justification spec.
/// * `span` - `PICTURE` span for compatibility diagnostics.
/// * `sink` - Diagnostic sink.
#[must_use]
pub(super) fn resolve_alphanumeric_with_usage(
    display_len: u32,
    usage: Option<&UsageKind>,
    justified: JustifiedSpec,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> HirType {
    match usage {
        Some(UsageKind::CompX | UsageKind::CompN | UsageKind::Comp5) => {
            if matches!(usage, Some(UsageKind::CompX | UsageKind::CompN)) && display_len > 16 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    String::from("`COMP-X` field cannot be larger than 16 bytes"),
                ));
            }
            let bw = u8::try_from(display_len.clamp(1, 16)).unwrap_or(8);
            let variant = if matches!(usage, Some(UsageKind::CompN)) {
                CompXUsageVariant::CompN
            } else {
                CompXUsageVariant::CompX
            };
            let dc = DigitCount::try_new(comp_x_alpha_digit_capacity(bw, variant))
                .unwrap_or(DigitCount::ONE);
            let endian = if matches!(usage, Some(UsageKind::CompX)) {
                BinaryEndianness::BigEndian
            } else {
                BinaryEndianness::Native
            };
            HirType::BinaryInt {
                byte_width: bw,
                digits: dc,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian,
                trunc: TruncationPolicy::FullBinaryRange,
            }
        }
        Some(UsageKind::National) => HirType::National {
            char_len: display_len.max(1),
            justified,
        },
        Some(UsageKind::Utf8) => {
            let mc = display_len.max(1);
            HirType::Utf8Chars {
                max_chars: mc,
                byte_len: mc.saturating_mul(4),
            }
        }
        Some(u) if !matches!(u, UsageKind::Display) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                format!("PICTURE clause not compatible with `USAGE {u:?}`"),
            ));
            HirType::Alphanumeric {
                byte_len: display_len.max(1),
                justified,
            }
        }
        _ => HirType::Alphanumeric {
            byte_len: display_len.max(1),
            justified,
        },
    }
}

/// Maps a pure numeric `PICTURE` + `USAGE` into `ZonedDecimal`, `PackedDecimal`, or `BinaryInt`.
///
/// # Arguments
///
/// * `num_spec` - Validated `(digits, scale, signed)` tuple.
/// * `clauses` - Item clauses.
/// * `blank_zero` - `BLANK WHEN ZERO` spec.
/// * `span` - Clause span.
/// * `dialect` - Active dialect config.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_numeric_storage(
    num_spec: (DigitCount, ScaleFactor, Signedness),
    clauses: &ElementaryClauses<'_>,
    blank_zero: BlankZeroSpec,
    span: SourceSpan,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    let (digits, scale, signed) = num_spec;
    match clauses.usage.unwrap_or(&UsageKind::Display) {
        UsageKind::PackedDecimal => HirType::PackedDecimal {
            digits,
            scale,
            sign: signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        UsageKind::Comp6 => {
            if signed == Signedness::Signed {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    String::from("`COMP-6` item cannot be signed (`S` in PICTURE)"),
                ));
            }
            HirType::PackedDecimal {
                digits,
                scale,
                sign: Signedness::Unsigned,
                unsigned_comp6: Comp6Mode::UnsignedComp6,
            }
        }
        UsageKind::Binary | UsageKind::Comp5 | UsageKind::CompX | UsageKind::CompN => {
            let is_comp5 = matches!(clauses.usage, Some(UsageKind::Comp5));
            let is_comp_x = matches!(clauses.usage, Some(UsageKind::CompX));
            let is_raw = is_comp_x || matches!(clauses.usage, Some(UsageKind::CompN));
            let eff_signed = if is_comp_x && signed == Signedness::Signed {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("ignoring sign for signed `COMP-X` item"),
                ));
                Signedness::Unsigned
            } else {
                signed
            };
            let endian = if is_comp5 || matches!(clauses.usage, Some(UsageKind::CompN)) {
                BinaryEndianness::Native
            } else if matches!(clauses.usage, Some(UsageKind::CompX)) {
                BinaryEndianness::BigEndian
            } else {
                dialect_binary_endian(dialect)
            };
            let trunc = if (is_comp5 && dialect.base_dialect != Dialect::Cobol2023) || is_raw {
                TruncationPolicy::FullBinaryRange
            } else if dialect.binary_truncate == TruncationMode::NoTrunc {
                TruncationPolicy::BinaryNoTrunc
            } else {
                TruncationPolicy::TruncateToPic
            };
            let bin_policy = if dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::Ibmcomp)
                == Some(&coblang_diag::FeatureDisposition::Ok)
            {
                BinarySizePolicy::TwoFourEight
            } else {
                dialect.binary_size
            };
            let byte_width = if is_raw {
                compute_comp_x_numeric_byte_width(digits.get())
            } else {
                compute_binary_byte_width(digits.get(), eff_signed, bin_policy)
            };
            HirType::BinaryInt {
                byte_width,
                digits,
                scale,
                sign: eff_signed,
                endian,
                trunc,
            }
        }
        _ => resolve_zoned_sign(
            digits,
            scale,
            signed,
            clauses.sign_clause,
            blank_zero,
            span,
            sink,
        ),
    }
}

/// Resolves `USAGE DISPLAY` zoned-decimal sign representation and `BLANK WHEN ZERO` rules.
///
/// # Arguments
///
/// * `digits` - Validated digit count.
/// * `scale` - Validated scale factor.
/// * `signed` - Signedness from `PIC S`.
/// * `sign_clause` - Optional `SIGN IS` clause.
/// * `blank_zero` - `BLANK WHEN ZERO` spec.
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_zoned_sign(
    digits: DigitCount,
    scale: ScaleFactor,
    signed: Signedness,
    sign_clause: Option<SignClause>,
    blank_zero: BlankZeroSpec,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> HirType {
    let sign = match (signed, sign_clause) {
        (Signedness::Unsigned, Some(_)) => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("`SIGN` clause requires `S` in numeric PICTURE"),
            ));
            NumericSignSpec::Unsigned
        }
        (Signedness::Unsigned, None) => NumericSignSpec::Unsigned,
        (Signedness::Signed, None) => NumericSignSpec::EmbeddedTrailing,
        (Signedness::Signed, Some(sc)) => map_sign_clause(sc),
    };
    HirType::ZonedDecimal {
        digits,
        scale,
        sign,
        blank_zero,
    }
}

/// Parses and validates a raw `PICTURE` string, expanding `(n)` repetition factors.
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` text.
/// * `span` - Source span for error reporting.
/// * `ctx` - Active [`PictureContext`].
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
#[must_use]
pub fn parse_picture_string(
    raw: &str,
    span: SourceSpan,
    ctx: PictureContext,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> ParsedPicture {
    let max_pic_chars = if dialect.is_gcobol_flavor() {
        255_usize
    } else {
        match dialect.base_dialect {
            Dialect::Cobol60
            | Dialect::Cobol61
            | Dialect::Cobol61Extended
            | Dialect::Cobol65
            | Dialect::Cobol68
            | Dialect::Cobol74 => 30_usize,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 => 50_usize,
            Dialect::Cobol2023 => 63_usize,
            _ => 255_usize,
        }
    };
    if raw.len() > max_pic_chars {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!(
                "PICTURE character-string length {} exceeds maximum {max_pic_chars}",
                raw.len()
            ),
        ));
    }

    let expanded = expand_picture_repetitions(raw, span, sink);

    let chars: Vec<char> = expanded.chars().collect();
    let mut seen_cur_syms: Vec<char> = Vec::new();
    for &ch in &chars {
        if let Some(entry) = ctx.lookup_currency(ch)
            && !seen_cur_syms.contains(&entry.pic_symbol)
        {
            seen_cur_syms.push(entry.pic_symbol);
        }
    }
    let distinct_cur = u8::try_from(seen_cur_syms.len()).unwrap_or(u8::MAX);
    let env = PicCharEnv {
        dec_ch: match ctx.decimal_point {
            DecimalPointKind::Period => '.',
            DecimalPointKind::Comma => ',',
        },
        grp_ch: match ctx.decimal_point {
            DecimalPointKind::Period => ',',
            DecimalPointKind::Comma => '.',
        },
        ctx,
        total_len: chars.len(),
        total_plus: chars.iter().filter(|&&c| c == '+').count(),
        total_minus: chars.iter().filter(|&&c| c == '-').count(),
        total_cur: chars
            .iter()
            .filter(|&&c| ctx.lookup_currency(c).is_some())
            .count(),
        distinct_cur,
        span,
    };

    let mut state = PicScanState::default();
    let mut idx = 0;
    while let Some(&raw_c) = chars.get(idx) {
        let c = raw_c.to_ascii_uppercase();
        if (c == 'C'
            && chars
                .get(idx + 1)
                .is_some_and(|n| n.eq_ignore_ascii_case(&'R')))
            || (c == 'D'
                && chars
                    .get(idx + 1)
                    .is_some_and(|n| n.eq_ignore_ascii_case(&'B')))
        {
            if (idx + 2 != chars.len() || state.has(PIC_SIGN))
                && !state
                    .ops
                    .iter()
                    .any(|op| matches!(op, PicEditOp::FixedCreditCr | PicEditOp::FixedDebitDb))
            {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    String::from(
                        "`CR`/`DB` must appear once at the end of a numeric-edited PICTURE",
                    ),
                ));
            }
            state.set(PIC_SIGN | PIC_NUM_EDIT);
            state.display_len += 2;
            state.ops.push(if c == 'C' {
                PicEditOp::FixedCreditCr
            } else {
                PicEditOp::FixedDebitDb
            });
            idx += 2;
            continue;
        }

        scan_single_pic_char(raw_c, idx, &env, &mut state, sink);
        idx += 1;
    }

    validate_numeric_edited_ops(&state.ops, &env, span, sink);
    finalize_parsed_picture(state, span, sink)
}

/// Fast-path O(1) parser for `X(n)` / `A(n)` / `N(n)` / `U(n)` pictures with `n > 65_535`.
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` text.
#[must_use]
pub(super) fn try_parse_large_vendor_picture(raw: &str) -> Option<ParsedPicture> {
    let bytes = raw.as_bytes();
    let (&sym, rest) = bytes.split_first()?;
    let (&open, rest) = rest.split_first()?;
    let (&close, digits) = rest.split_last()?;
    if open != b'(' || close != b')' || digits.is_empty() || !digits.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let sig_digits = {
        let first_nz = digits
            .iter()
            .position(|&b| b != b'0')
            .unwrap_or(digits.len());
        digits.get(first_nz..).unwrap_or(&[])
    };
    if sig_digits.is_empty() || sig_digits.len() > 10 {
        return None;
    }
    let kind = match sym.to_ascii_uppercase() {
        b'X' => PictureFlavor::Alphanumeric,
        b'A' => PictureFlavor::Alphabetic,
        b'N' => PictureFlavor::National,
        b'U' => PictureFlavor::Utf8,
        _ => return None,
    };
    let mut count = 0_u64;
    for &b in sig_digits {
        count = count * 10 + u64::from(b - b'0');
    }
    if count <= MAX_EXPANDED_PICTURE_LEN as u64 {
        return None;
    }
    Some(ParsedPicture {
        ops: Vec::new(),
        display_len: u32::try_from(count).unwrap_or(u32::MAX),
        digit_positions: 0,
        scale: 0,
        signed: Signedness::Unsigned,
        kind,
        var_len: PicVariableLength::Fixed,
    })
}
