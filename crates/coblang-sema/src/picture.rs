//! Clean-room COBOL `PICTURE` parser, validator, and `PicEditOp` bytecode compiler.

use coblang_common::{Dialect, DigitCount, ScaleFactor, SourceSpan, TargetDataModel};
use coblang_diag::{
    BinaryByteOrder, BinarySizePolicy, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    DisplayFormatMode, SymbolInterner, TruncationMode, WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, FloatBinaryWidth, FloatDecimalWidth, HirType,
    JustifiedSpec, NumericSignSpec, PicEditOp, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, Cobol60ClassKind, Cobol60EditKind, Cobol60ElementarySpec,
    Cobol60PointDirection, Cobol60PointUnit, Cobol60SignPresence, Cobol60SizeUnit,
    DecimalPointKind, JustificationMode, SignClause, SignPlacement, SignSeparation,
    SpecialNamesParagraph, UsageKind,
};

/// Single compiled `CURRENCY SIGN IS <lit> [WITH PICTURE SYMBOL <sym>]` binding in [`PictureContext`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrencySymbolEntry {
    /// Single-character symbol matched in `PICTURE` strings (e.g. `'$'`, `'@'`, `'&'`).
    pub pic_symbol: char,
    /// Inline byte buffer of the displayed currency string (up to 23 bytes).
    pub sign_bytes: [u8; 23],
    /// Active byte length inside `sign_bytes` (`1..=23`).
    pub sign_len: u8,
}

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

/// Environment parameters governing `PICTURE` interpretation in the current unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureContext {
    /// Active decimal separator (`Period` vs `Comma`).
    pub decimal_point: DecimalPointKind,
    /// Active primary currency picture symbol (`'$'` by default).
    pub currency_symbol: char,
    /// Fixed-capacity table of declared `SPECIAL-NAMES` currency symbols (up to 8).
    pub currencies: [CurrencySymbolEntry; 8],
    /// Number of active entries in `currencies` (`0` uses `currency_symbol` single-char fallback).
    pub currency_count: u8,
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

/// Bundled Data Division item clauses paired with `PICTURE` during elementary type compilation.
#[derive(Debug, Clone, Copy)]
pub struct ElementaryClauses<'a> {
    /// Optional raw `PICTURE` character-string and its span.
    pub raw_pic: Option<(&'a str, SourceSpan)>,
    /// Span of the enclosing data entry.
    pub entry_span: SourceSpan,
    /// Active `DECIMAL-POINT` and `CURRENCY` context.
    pub pic_ctx: PictureContext,
    /// Optional explicit or group-inherited `USAGE`.
    pub usage: Option<&'a UsageKind>,
    /// Optional explicit `SIGN` clause.
    pub sign_clause: Option<SignClause>,
    /// `JUSTIFIED` mode.
    pub justified: JustificationMode,
    /// `BLANK WHEN ZERO` mode.
    pub blank_zero: BlankWhenZeroMode,
}

/// Variable-length `L` indicator status of a [`ParsedPicture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PicVariableLength {
    /// Fixed-length `PICTURE` string (no `'L'` indicator).
    Fixed,
    /// Valid leading `'L'` variable-length indicator at index `0`.
    LeadingL,
    /// Invalid non-leading `'L'` indicator (`idx > 0`).
    MisplacedL,
}

/// Intermediate classification of an expanded `PICTURE` string prior to `USAGE` combination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPicture {
    /// Compiled editing/slot operations.
    pub ops: Vec<PicEditOp>,
    /// Total display character/byte positions.
    pub display_len: u32,
    /// Total numeric digit positions (`9`, `Z`, `*`, floating sign/currency digits).
    pub digit_positions: u32,
    /// Effective decimal scale (`-38..=38`).
    pub scale: i16,
    /// Whether `S` or editing signs (`+`, `-`, `CR`, `DB`) are present.
    pub signed: Signedness,
    /// Dominant character class.
    pub kind: PictureFlavor,
    /// ISO 2023 `'L'` variable-length status.
    pub var_len: PicVariableLength,
}

/// Syntactic category of a `PICTURE` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureFlavor {
    /// Pure `A(...)`.
    Alphabetic,
    /// Pure `X(...)` or mixed `A`/`X`/`9` without editing symbols.
    Alphanumeric,
    /// `A`/`X`/`9` combined with `B`, `0`, or `/`.
    AlphanumericEdited,
    /// Pure `[S][P...]9(...)[V9(...)][P...]`.
    Numeric,
    /// Numeric with editing symbols (`Z`, `*`, `.`, `,`, `+`, `-`, `CR`, `DB`, `$`, `B`, `0`, `/`).
    NumericEdited,
    /// Pure `N(...)`.
    National,
    /// `N` with `B`, `0`, `/`.
    NationalEdited,
    /// Pure `U(...)`.
    Utf8,
    /// Pure `1(...)` bit/boolean.
    Bit,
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
fn resolve_pictureless_usage(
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
const fn fixed_64bit_digits(dialect: &DialectConfig) -> u8 {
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
fn fixed_c_long_int(signed: Signedness, dialect: &DialectConfig) -> HirType {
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
fn validate_elementary_clause_pairs(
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
fn combine_picture_and_usage(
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
fn validate_picture_l_rules(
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
fn resolve_numeric_edited_type(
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
fn check_char_picture_usage_compat(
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
fn emit_gnu_unfinished_usage_warnings(ty: &HirType, span: SourceSpan, sink: &mut DiagnosticSink) {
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
fn resolve_alphanumeric_with_usage(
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
fn resolve_numeric_storage(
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

/// Maps a syntactic [`SignClause`] to its HIR [`NumericSignSpec`].
///
/// # Arguments
///
/// * `sc` - Parsed `SIGN IS` clause.
#[must_use]
pub(crate) const fn map_sign_clause(sc: SignClause) -> NumericSignSpec {
    match (sc.placement, sc.separation) {
        (SignPlacement::Trailing, SignSeparation::Embedded) => NumericSignSpec::EmbeddedTrailing,
        (SignPlacement::Leading, SignSeparation::Embedded) => NumericSignSpec::EmbeddedLeading,
        (SignPlacement::Trailing, SignSeparation::SeparateCharacter) => {
            NumericSignSpec::SeparateTrailing
        }
        (SignPlacement::Leading, SignSeparation::SeparateCharacter) => {
            NumericSignSpec::SeparateLeading
        }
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
fn resolve_zoned_sign(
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
fn try_parse_large_vendor_picture(raw: &str) -> Option<ParsedPicture> {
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

/// Bitmask flags tracking seen symbols and emitted errors inside [`validate_numeric_edited_ops`].
const NE_SEEN_Z: u16 = 1 << 0;
/// Seen `*` suppression op.
const NE_SEEN_STAR: u16 = 1 << 1;
/// Seen `9` digit slot.
const NE_SEEN_9: u16 = 1 << 2;
/// Seen decimal point (`V` or `.`).
const NE_SEEN_DEC: u16 = 1 << 3;
/// Seen floating currency symbol.
const NE_SEEN_FLOAT_CUR: u16 = 1 << 4;
/// Seen simple insertion (`B`, `0`, `/`).
const NE_SEEN_SIMPLE_INS: u16 = 1 << 5;
/// Seen trailing fixed currency symbol.
const NE_SEEN_TRAIL_CUR: u16 = 1 << 6;
/// Already emitted `Z`+`*` conflict diagnostic.
const NE_REP_Z_STAR: u16 = 1 << 7;
/// Already emitted floating-after-`9` diagnostic.
const NE_REP_FLOAT_9: u16 = 1 << 8;
/// Already emitted `Z`/`*`-after-floating-currency diagnostic.
const NE_REP_Z_CUR: u16 = 1 << 9;
/// Already emitted fixed-currency ordering diagnostic.
const NE_REP_FIXED_CUR: u16 = 1 << 10;

/// Zero-suppression fill symbol in a numeric-edited `PICTURE` string.
#[derive(Clone, Copy)]
enum SuppressionSymbol {
    /// Blank-fill zero suppression (`Z`).
    SpaceZ,
    /// Check-protect asterisk suppression (`*`).
    Asterisk,
}

/// Checks `Z` or `*` suppression ordering rules during numeric-edited validation.
///
/// # Arguments
///
/// * `symbol` - Suppression fill symbol (`Z` vs `*`).
/// * `flags` - Mutable `NE_*` bitmask.
/// * `span` - `PICTURE` clause span.
/// * `sink` - Diagnostic sink.
fn check_suppression_op(
    symbol: SuppressionSymbol,
    flags: &mut u16,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let (this_bit, other_bit) = match symbol {
        SuppressionSymbol::Asterisk => (NE_SEEN_STAR, NE_SEEN_Z),
        SuppressionSymbol::SpaceZ => (NE_SEEN_Z, NE_SEEN_STAR),
    };
    *flags |= this_bit;
    if (*flags & other_bit) != 0 && (*flags & NE_REP_Z_STAR) == 0 {
        *flags |= NE_REP_Z_STAR;
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("cannot combine `Z` and `*` in PICTURE string"),
        ));
    }
    if (*flags & NE_SEEN_FLOAT_CUR) != 0
        && (*flags & NE_SEEN_DEC) == 0
        && (*flags & NE_REP_Z_CUR) == 0
    {
        *flags |= NE_REP_Z_CUR;
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("`Z` or `*` before decimal point cannot follow floating currency"),
        ));
    }
}

/// Validates numeric-edited symbol ordering, mutually exclusive suppression/sign sets, and currency placement.
///
/// # Arguments
///
/// * `ops` - Compiled [`PicEditOp`] sequence.
/// * `env` - Precomputed per-string counts.
/// * `span` - `PICTURE` clause span.
/// * `sink` - Diagnostic sink.
fn validate_numeric_edited_ops(
    ops: &[PicEditOp],
    env: &PicCharEnv,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let multi_cnt =
        u8::from(env.total_plus > 1) + u8::from(env.total_minus > 1) + u8::from(env.total_cur > 1);
    if env.distinct_cur > 1 || multi_cnt > 1 || (env.total_plus > 0 && env.total_minus > 0) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("conflicting `+`, `-`, or currency repetition in PICTURE string"),
        ));
        return;
    }
    let mut flags: u16 = 0;
    for op in ops {
        match op {
            PicEditOp::ZeroSuppressSpace => {
                check_suppression_op(SuppressionSymbol::SpaceZ, &mut flags, span, sink);
            }
            PicEditOp::ZeroSuppressAsterisk => {
                check_suppression_op(SuppressionSymbol::Asterisk, &mut flags, span, sink);
            }
            PicEditOp::DigitSlot => {
                flags |= NE_SEEN_9;
                if (flags & NE_SEEN_TRAIL_CUR) != 0 && (flags & NE_REP_FIXED_CUR) == 0 {
                    flags |= NE_REP_FIXED_CUR;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("`9` cannot follow trailing currency symbol in PICTURE"),
                    ));
                }
            }
            PicEditOp::ImpliedDecimal | PicEditOp::InsertDecimalPoint => flags |= NE_SEEN_DEC,
            PicEditOp::FloatingSignPlus
            | PicEditOp::FloatingSignMinus
            | PicEditOp::FloatingCurrency(_)
            | PicEditOp::FloatingCurrencyPrefixByte(_) => {
                if matches!(
                    op,
                    PicEditOp::FloatingCurrency(_) | PicEditOp::FloatingCurrencyPrefixByte(_)
                ) {
                    flags |= NE_SEEN_FLOAT_CUR;
                }
                if (flags & NE_SEEN_9) != 0 && (flags & NE_REP_FLOAT_9) == 0 {
                    flags |= NE_REP_FLOAT_9;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("floating sign or currency symbol cannot follow `9`"),
                    ));
                }
            }
            PicEditOp::InsertBlank | PicEditOp::InsertZero | PicEditOp::InsertSlash => {
                flags |= NE_SEEN_SIMPLE_INS;
                if (flags & NE_SEEN_TRAIL_CUR) != 0 && (flags & NE_REP_FIXED_CUR) == 0 {
                    flags |= NE_REP_FIXED_CUR;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("`B`, `0`, or `/` cannot follow trailing currency symbol"),
                    ));
                }
            }
            PicEditOp::FixedCurrency(_) => {
                if (flags & (NE_SEEN_9 | NE_SEEN_Z | NE_SEEN_STAR)) != 0 {
                    flags |= NE_SEEN_TRAIL_CUR;
                } else if (flags & NE_SEEN_SIMPLE_INS) != 0 && (flags & NE_REP_FIXED_CUR) == 0 {
                    flags |= NE_REP_FIXED_CUR;
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        String::from("leading currency symbol cannot follow `B`, `0`, or `/`"),
                    ));
                }
            }
            _ => {}
        }
    }
}

/// Precomputed per-string character totals for `scan_single_pic_char`.
#[derive(Debug, Clone, Copy)]
struct PicCharEnv {
    /// Decimal point character.
    dec_ch: char,
    /// Grouping separator character.
    grp_ch: char,
    /// Active [`PictureContext`] including multi-currency table.
    ctx: PictureContext,
    /// Expanded string length.
    total_len: usize,
    /// Total `'+'` count.
    total_plus: usize,
    /// Total `'-'` count.
    total_minus: usize,
    /// Total currency symbol count.
    total_cur: usize,
    /// Number of distinct currency picture symbols encountered in this `PICTURE`.
    distinct_cur: u8,
    /// Clause span.
    span: SourceSpan,
}

/// Bitflag for `'A'` seen in `PICTURE`.
const PIC_A: u16 = 1 << 0;
/// Bitflag for `'X'` seen in `PICTURE`.
const PIC_X: u16 = 1 << 1;
/// Bitflag for `'9'` seen in `PICTURE`.
const PIC_9: u16 = 1 << 2;
/// Bitflag for `'N'` seen in `PICTURE`.
const PIC_N: u16 = 1 << 3;
/// Bitflag for `'U'` seen in `PICTURE`.
const PIC_U: u16 = 1 << 4;
/// Bitflag for `'1'` seen in `PICTURE`.
const PIC_BIT: u16 = 1 << 5;
/// Bitflag for `B`, `0`, or `/` seen in `PICTURE`.
const PIC_SIMPLE_INS: u16 = 1 << 6;
/// Bitflag for numeric editing (`Z`, `*`, `.`, `,`, `+`, `-`, `CR`, `DB`, `$`).
const PIC_NUM_EDIT: u16 = 1 << 7;
/// Bitflag for any sign indicator (`S`, `+`, `-`, `CR`, `DB`).
const PIC_SIGN: u16 = 1 << 8;
/// Bitflag for explicit `'S'`.
const PIC_S: u16 = 1 << 9;
/// Bitflag for decimal point (`V` or `.`/`,`).
const PIC_DEC: u16 = 1 << 10;
/// Bitflag for ISO 2023 `'L'` variable-length symbol.
const PIC_L: u16 = 1 << 11;
/// Bitflag for `'L'` appearing after index `0`.
const PIC_L_BAD_POS: u16 = 1 << 12;

/// Mutable accumulator used while scanning expanded `PICTURE` characters.
#[derive(Debug, Default)]
struct PicScanState {
    /// Compiled editing ops.
    ops: Vec<PicEditOp>,
    /// Display byte/char count.
    display_len: u32,
    /// Digit slots before decimal point.
    int_digits: u32,
    /// Digit slots after decimal point.
    frac_digits: u32,
    /// Leading `P` scaling count.
    leading_p: i16,
    /// Trailing `P` scaling count.
    trailing_p: i16,
    /// Packed `PIC_*` bitflags.
    flags: u16,
    /// Count of floating `+` occurrences.
    floating_plus: u32,
    /// Count of floating `-` occurrences.
    floating_minus: u32,
    /// Count of floating currency occurrences.
    floating_cur: u32,
}

impl PicScanState {
    /// Returns `true` if any bit in `mask` is set.
    ///
    /// # Arguments
    ///
    /// * `mask` - `PIC_*` bitmask to test.
    #[must_use]
    const fn has(&self, mask: u16) -> bool {
        (self.flags & mask) != 0
    }

    /// Sets `mask` bits in `self.flags`.
    ///
    /// # Arguments
    ///
    /// * `mask` - `PIC_*` bitmask to set.
    const fn set(&mut self, mask: u16) {
        self.flags |= mask;
    }

    /// Increments `frac_digits` if past decimal point, else `int_digits`.
    const fn add_digit_slot(&mut self) {
        if self.has(PIC_DEC) {
            self.frac_digits += 1;
        } else {
            self.int_digits += 1;
        }
    }
}

/// Processes one character in an expanded `PICTURE` string.
///
/// # Arguments
///
/// * `raw_c` - Raw character from expanded `PICTURE` string.
/// * `idx` - Character index.
/// * `env` - Precomputed [`PicCharEnv`].
/// * `st` - Mutable scan state.
/// * `sink` - Diagnostic sink.
fn scan_single_pic_char(
    raw_c: char,
    idx: usize,
    env: &PicCharEnv,
    st: &mut PicScanState,
    sink: &mut DiagnosticSink,
) {
    if env.ctx.lookup_currency(raw_c).is_some() {
        scan_sign_or_currency_char(raw_c, idx, env, st, sink);
        return;
    }
    let c = raw_c.to_ascii_uppercase();
    match c {
        'S' => {
            if idx != 0 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    String::from("`S` may only appear once as the first character of PICTURE"),
                ));
            }
            st.set(PIC_S | PIC_SIGN);
        }
        'V' => {
            if st.has(PIC_DEC) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    String::from("multiple decimal points (`V`/`.`) in PICTURE"),
                ));
            }
            st.set(PIC_DEC);
            st.ops.push(PicEditOp::ImpliedDecimal);
        }
        'P' => scan_p_scaling(env.span, st, sink),
        '9' => {
            st.set(PIC_9);
            st.display_len += 1;
            st.add_digit_slot();
            st.ops.push(PicEditOp::DigitSlot);
        }
        'A' | 'X' | 'N' | 'U' | '1' => {
            let (flag, op) = match c {
                'A' => (PIC_A, PicEditOp::AlphaSlot),
                'X' => (PIC_X, PicEditOp::AnyCharSlot),
                'N' => (PIC_N, PicEditOp::NationalSlot),
                'U' => (PIC_U, PicEditOp::Utf8Slot),
                _ => (PIC_BIT, PicEditOp::BitSlot),
            };
            st.set(flag);
            st.display_len += 1;
            st.ops.push(op);
        }
        'Z' | '*' => {
            st.set(PIC_NUM_EDIT);
            st.display_len += 1;
            st.add_digit_slot();
            st.ops.push(if c == 'Z' {
                PicEditOp::ZeroSuppressSpace
            } else {
                PicEditOp::ZeroSuppressAsterisk
            });
        }
        'B' | '0' | '/' => {
            st.set(PIC_SIMPLE_INS);
            st.display_len += 1;
            st.ops.push(match c {
                'B' => PicEditOp::InsertBlank,
                '0' => PicEditOp::InsertZero,
                _ => PicEditOp::InsertSlash,
            });
        }
        'L' => {
            if idx != 0 {
                st.set(PIC_L_BAD_POS);
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    String::from("L must be at start of PICTURE string"),
                ));
                if st.has(PIC_A | PIC_X) {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(env.span),
                        String::from("L cannot follow A or X"),
                    ));
                }
            }
            st.set(PIC_L);
        }
        _ => scan_sign_or_currency_char(raw_c, idx, env, st, sink),
    }
}

/// Processes `'P'` scaling position inside `PICTURE`.
///
/// # Arguments
///
/// * `span` - Clause span.
/// * `st` - Mutable scan state.
/// * `sink` - Diagnostic sink.
fn scan_p_scaling(span: SourceSpan, st: &mut PicScanState, sink: &mut DiagnosticSink) {
    if st.has(PIC_DEC) {
        if st.frac_digits == 0
            && (st.leading_p == 0 || st.ops.last() == Some(&PicEditOp::ScalingPosition))
        {
            st.leading_p = st.leading_p.saturating_add(1);
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("`P` must be at start or end of PICTURE string"),
            ));
        }
    } else if st.int_digits > 0 {
        st.trailing_p = st.trailing_p.saturating_add(1);
    } else {
        st.set(PIC_DEC);
        st.leading_p = st.leading_p.saturating_add(1);
    }
    st.ops.push(PicEditOp::ScalingPosition);
}

/// Processes `.`/`,`/`+`/`-`/currency/invalid characters in `PICTURE`.
///
/// # Arguments
///
/// * `raw_c` - Raw character from expanded `PICTURE` string.
/// * `idx` - Character index.
/// * `env` - Precomputed [`PicCharEnv`].
/// * `st` - Mutable scan state.
/// * `sink` - Diagnostic sink.
fn scan_sign_or_currency_char(
    raw_c: char,
    idx: usize,
    env: &PicCharEnv,
    st: &mut PicScanState,
    sink: &mut DiagnosticSink,
) {
    let c = raw_c.to_ascii_uppercase();
    if c == env.dec_ch {
        if st.has(PIC_DEC) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(env.span),
                String::from("multiple decimal points in PICTURE"),
            ));
        }
        st.set(PIC_DEC | PIC_NUM_EDIT);
        st.display_len += 1;
        st.ops.push(PicEditOp::InsertDecimalPoint);
    } else if c == env.grp_ch {
        st.set(PIC_NUM_EDIT);
        st.display_len += 1;
        st.ops.push(PicEditOp::InsertGroupSep);
    } else if c == '+' || c == '-' {
        st.set(PIC_NUM_EDIT | PIC_SIGN);
        st.display_len += 1;
        let is_plus = c == '+';
        let total = if is_plus {
            env.total_plus
        } else {
            env.total_minus
        };
        if total > 1 {
            let cnt = if is_plus {
                st.floating_plus += 1;
                st.floating_plus
            } else {
                st.floating_minus += 1;
                st.floating_minus
            };
            if cnt > 1 {
                st.add_digit_slot();
            }
            st.ops.push(if is_plus {
                PicEditOp::FloatingSignPlus
            } else {
                PicEditOp::FloatingSignMinus
            });
        } else {
            if idx != 0 && idx + 1 != env.total_len && !(env.total_plus > 0 && env.total_minus > 0)
            {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(env.span),
                    format!("fixed `{c}` sign must be leading or trailing in PICTURE"),
                ));
            }
            st.ops.push(if is_plus {
                PicEditOp::FixedSignPlus
            } else {
                PicEditOp::FixedSignMinus
            });
        }
    } else if let Some(cur_entry) = env.ctx.lookup_currency(raw_c) {
        st.set(PIC_NUM_EDIT);
        let bytes = cur_entry.active_bytes();
        let last_ch = bytes.last().copied().map_or('$', char::from);
        if env.total_cur > 1 {
            st.floating_cur += 1;
            if st.floating_cur == 1 {
                st.display_len += u32::try_from(bytes.len()).unwrap_or(1);
                for &b in bytes.iter().take(bytes.len().saturating_sub(1)) {
                    st.ops.push(PicEditOp::FloatingCurrencyPrefixByte(b));
                }
            } else {
                st.display_len += 1;
                st.add_digit_slot();
            }
            st.ops.push(PicEditOp::FloatingCurrency(last_ch));
        } else {
            st.display_len += u32::try_from(bytes.len()).unwrap_or(1);
            for &b in bytes {
                st.ops.push(PicEditOp::FixedCurrency(char::from(b)));
            }
        }
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(env.span),
            format!("invalid symbol `{c}` in PICTURE character-string"),
        ));
    }
}

/// Validates cross-category combinations and produces [`ParsedPicture`].
///
/// # Arguments
///
/// * `st` - Accumulated scan state.
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
fn finalize_parsed_picture(
    st: PicScanState,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> ParsedPicture {
    if st.has(PIC_A | PIC_X) && (st.has(PIC_S | PIC_DEC | PIC_NUM_EDIT) || st.trailing_p > 0) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("alphanumeric `A`/`X` symbols cannot combine with `S`, `V`, `P`, or numeric editing"),
        ));
    }
    if st.has(PIC_N) && st.has(PIC_A | PIC_X | PIC_9 | PIC_U | PIC_BIT) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("national `N` symbol cannot mix with `A`, `X`, `9`, `U`, or `1`"),
        ));
    }
    if st.has(PIC_S) && st.has(PIC_NUM_EDIT) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("`S` cannot combine with numeric editing symbols in PICTURE"),
        ));
    }

    let digit_positions = st.int_digits + st.frac_digits;
    let kind = classify_picture_flavor(&st, digit_positions, span, sink);
    let frac_i16 = i16::try_from(st.frac_digits).unwrap_or(38);
    let raw_scale = if st.trailing_p > 0 {
        -st.trailing_p
    } else {
        frac_i16.saturating_add(st.leading_p)
    };
    let clamped_scale = raw_scale.clamp(-38, 38);
    let signed = if st.has(PIC_SIGN) {
        Signedness::Signed
    } else {
        Signedness::Unsigned
    };

    let var_len = if st.has(PIC_L_BAD_POS) {
        PicVariableLength::MisplacedL
    } else if st.has(PIC_L) {
        PicVariableLength::LeadingL
    } else {
        PicVariableLength::Fixed
    };

    ParsedPicture {
        ops: st.ops,
        display_len: st.display_len,
        digit_positions,
        scale: clamped_scale,
        signed,
        kind,
        var_len,
    }
}

/// Classifies the [`PictureFlavor`] from accumulated flags and emits zero-digit errors.
///
/// # Arguments
///
/// * `st` - Scan state.
/// * `digit_positions` - Total digit count.
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
fn classify_picture_flavor(
    st: &PicScanState,
    digit_positions: u32,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> PictureFlavor {
    if st.has(PIC_N) {
        if st.has(PIC_SIMPLE_INS) {
            PictureFlavor::NationalEdited
        } else {
            PictureFlavor::National
        }
    } else if st.has(PIC_U) {
        PictureFlavor::Utf8
    } else if st.has(PIC_BIT) {
        PictureFlavor::Bit
    } else if st.has(PIC_X) || (st.has(PIC_A) && st.has(PIC_9)) {
        if st.has(PIC_SIMPLE_INS) {
            PictureFlavor::AlphanumericEdited
        } else {
            PictureFlavor::Alphanumeric
        }
    } else if st.has(PIC_A) {
        if st.has(PIC_SIMPLE_INS) {
            PictureFlavor::AlphanumericEdited
        } else {
            PictureFlavor::Alphabetic
        }
    } else if st.has(PIC_NUM_EDIT | PIC_SIMPLE_INS) {
        if digit_positions == 0 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("numeric-edited PICTURE must represent at least one digit position"),
            ));
        }
        PictureFlavor::NumericEdited
    } else {
        if digit_positions == 0 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(span),
                String::from("empty or zero-digit PICTURE character-string"),
            ));
        }
        PictureFlavor::Numeric
    }
}

/// Hard safeguard cap on total expanded `PICTURE` characters (`65_535`).
const MAX_EXPANDED_PICTURE_LEN: usize = 65_535;

/// Advances `idx` past the next closing `')'` (if present) during `PICTURE` repetition error recovery.
///
/// # Arguments
///
/// * `chars` - `PICTURE` character slice.
/// * `idx` - Mutable cursor index.
fn skip_past_closing_paren(chars: &[char], idx: &mut usize) {
    while chars.get(*idx).is_some_and(|&ch| ch != ')') {
        *idx += 1;
    }
    if chars.get(*idx) == Some(&')') {
        *idx += 1;
    }
}

/// Expands `char(count)` repetition factors inside `raw` (e.g. `S9(4)V9(2)` -> `S9999V99`).
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` string.
/// * `span` - Source span for malformed repetition diagnostics.
/// * `sink` - Diagnostic sink.
#[must_use]
fn expand_picture_repetitions(raw: &str, span: SourceSpan, sink: &mut DiagnosticSink) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    let chars: Vec<char> = raw.chars().collect();
    let mut idx = 0;
    while let Some(&c) = chars.get(idx) {
        if c == '(' {
            if !expand_paren_repetition(&chars, &mut idx, &mut out, span, sink) {
                break;
            }
        } else {
            if out.len() >= MAX_EXPANDED_PICTURE_LEN {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("expanded PICTURE exceeds maximum length {MAX_EXPANDED_PICTURE_LEN}"),
                ));
                break;
            }
            out.push(c);
            idx += 1;
        }
    }
    out
}

/// Expands a single `(...)` repetition factor starting at `*idx`, returning `false` when scanning must stop.
///
/// # Arguments
///
/// * `chars` - Collected `PICTURE` characters.
/// * `idx` - Mutable cursor pointing at `'('`.
/// * `out` - Expanded output buffer.
/// * `span` - Source span for diagnostics.
/// * `sink` - Diagnostic sink.
fn expand_paren_repetition(
    chars: &[char],
    idx: &mut usize,
    out: &mut String,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> bool {
    if *idx > 0 && chars.get(*idx - 1) == Some(&')') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("parentheses must be preceded by a PICTURE symbol"),
        ));
        skip_past_closing_paren(chars, idx);
        return true;
    }
    let Some(prev) = out.chars().last() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("repetition factor `(...)` has no preceding PICTURE symbol"),
        ));
        skip_past_closing_paren(chars, idx);
        return true;
    };
    if let Some([p2, p1]) = chars.get(idx.wrapping_sub(2)..*idx)
        && p1.eq_ignore_ascii_case(p2)
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(span),
            String::from("uncommon parentheses in PICTURE string"),
        ));
    }
    let mut end = *idx + 1;
    while chars.get(end).is_some_and(|&ch| ch != ')') {
        end += 1;
    }
    if chars.get(end) != Some(&')') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("unclosed `(` in PICTURE repetition factor"),
        ));
        return false;
    }
    let num_str: String = chars.get(*idx + 1..end).into_iter().flatten().collect();
    let sig = num_str.trim_start_matches('0');
    if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) && sig.len() > 10 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            String::from("only up to 10 significant digits are permitted within parentheses"),
        ));
    } else {
        match num_str.parse::<usize>() {
            Ok(n) if (1..=MAX_EXPANDED_PICTURE_LEN).contains(&n) => {
                let extra = n - 1;
                if out.len().saturating_add(extra) > MAX_EXPANDED_PICTURE_LEN {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0006InvalidPicture,
                        Some(span),
                        format!(
                            "expanded PICTURE exceeds maximum length {MAX_EXPANDED_PICTURE_LEN}"
                        ),
                    ));
                    let remaining = MAX_EXPANDED_PICTURE_LEN.saturating_sub(out.len());
                    out.extend(core::iter::repeat_n(prev, remaining));
                    return false;
                }
                out.extend(core::iter::repeat_n(prev, extra));
            }
            _ => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("invalid PICTURE repetition count `({num_str})`"),
                ));
            }
        }
    }
    *idx = end + 1;
    if num_str.contains('(') {
        while chars.get(*idx) == Some(&')') {
            *idx += 1;
        }
    }
    true
}

/// Computes exact unsigned byte width for `PIC 9(d) COMP-X` / `COMP-N` (`ceil(log256(10^d))`).
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=38`).
#[must_use]
const fn compute_comp_x_numeric_byte_width(digits: u8) -> u8 {
    match digits {
        1..=2 => 1,
        3..=4 => 2,
        5..=7 => 3,
        8..=9 => 4,
        10..=12 => 5,
        13..=14 => 6,
        15..=16 => 7,
        17..=19 => 8,
        20..=21 => 9,
        22..=24 => 10,
        25..=26 => 11,
        27..=28 => 12,
        29..=31 => 13,
        32..=33 => 14,
        34..=36 => 15,
        _ => 16,
    }
}

/// Vendor raw binary usage variant (`COMP-X` vs `COMP-N`).
#[derive(Clone, Copy)]
enum CompXUsageVariant {
    /// Big-endian `COMP-X` (8-byte display width = 19 digits).
    CompX,
    /// Native-endian `COMP-N` (8-byte display width = 20 digits).
    CompN,
}

/// Computes equivalent decimal display digit width for `PIC X(bw) COMP-X` / `COMP-N`.
///
/// # Arguments
///
/// * `byte_width` - Storage width in bytes (`1..=16`).
/// * `variant` - `COMP-X` vs `COMP-N` representation variant.
#[must_use]
const fn comp_x_alpha_digit_capacity(byte_width: u8, variant: CompXUsageVariant) -> u8 {
    match byte_width {
        1 => 3,
        2 => 5,
        3 => 8,
        4 => 10,
        5 => 13,
        6 => 15,
        7 => 17,
        8 => match variant {
            CompXUsageVariant::CompN => 20,
            CompXUsageVariant::CompX => 19,
        },
        9 => 22,
        10 => 25,
        11 => 27,
        12 => 29,
        13 => 32,
        14 => 34,
        15 => 37,
        _ => 38,
    }
}

/// Validates and clamps `digit_positions` to `1..=max_digits`, emitting `E0006InvalidPicture` on overflow.
///
/// # Arguments
///
/// * `digit_positions` - Parsed digit count.
/// * `max_digits` - Dialect maximum digit count (`18` or `38`).
/// * `span` - Source span.
/// * `sink` - Diagnostic sink.
fn clamp_digits(
    digit_positions: u32,
    max_digits: u8,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) -> DigitCount {
    if digit_positions > u32::from(max_digits) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!("numeric PICTURE has {digit_positions} digits (maximum is {max_digits})"),
        ));
    }
    let clamped = u8::try_from(digit_positions.clamp(1, 38)).unwrap_or(1);
    DigitCount::try_new(clamped).unwrap_or(DigitCount::ONE)
}

/// Constructs a pictureless `HirType::BinaryInt` for `BINARY-CHAR/SHORT/LONG/DOUBLE`.
///
/// # Arguments
///
/// * `byte_width` - Storage width (`1`, `2`, `4`, or `8`).
/// * `digits_raw` - Equivalent decimal precision.
/// * `sign` - Signed vs unsigned.
/// * `endian` - Target byte order.
#[must_use]
fn fixed_bin_int(
    byte_width: u8,
    digits_raw: u8,
    sign: Signedness,
    endian: BinaryEndianness,
) -> HirType {
    let digits = DigitCount::try_new(digits_raw).unwrap_or(DigitCount::ONE);
    HirType::BinaryInt {
        byte_width,
        digits,
        scale: ScaleFactor::ZERO,
        sign,
        endian,
        trunc: TruncationPolicy::FullBinaryRange,
    }
}

/// Maps `DialectConfig::binary_byteorder` to [`BinaryEndianness`].
///
/// # Arguments
///
/// * `dialect` - Active dialect config.
#[must_use]
const fn dialect_binary_endian(dialect: &DialectConfig) -> BinaryEndianness {
    match dialect.binary_byteorder {
        BinaryByteOrder::Native => BinaryEndianness::Native,
        BinaryByteOrder::BigEndian => BinaryEndianness::BigEndian,
    }
}

/// Computes `BINARY`/`COMP` byte width from decimal `digits`, `sign`, and [`BinarySizePolicy`].
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=38`).
/// * `sign` - Declared [`Signedness`].
/// * `policy` - Dialect `binary-size` policy.
#[must_use]
const fn compute_binary_byte_width(digits: u8, sign: Signedness, policy: BinarySizePolicy) -> u8 {
    match policy {
        BinarySizePolicy::TwoFourEight => match digits {
            1..=4 => 2,
            5..=9 => 4,
            10..=18 => 8,
            _ => 16,
        },
        BinarySizePolicy::OneTwoFourEight => match digits {
            1..=2 => 1,
            3..=4 => 2,
            5..=9 => 4,
            10..=18 => 8,
            _ => 16,
        },
        BinarySizePolicy::OneToEight => match (sign, digits) {
            (_, 1..=2) => 1,
            (_, 3..=4) => 2,
            (_, 5..=6) | (Signedness::Unsigned, 7) => 3,
            (Signedness::Signed, 7) | (_, 8..=9) => 4,
            (_, 10..=11) | (Signedness::Unsigned, 12) => 5,
            (Signedness::Signed, 12) | (_, 13..=14) => 6,
            (_, 15..=16) => 7,
            (_, 17..=18) => 8,
            _ => 16,
        },
    }
}

/// Returns `true` for `USAGE` representations that forbid an accompanying `PICTURE` clause.
///
/// # Arguments
///
/// * `u` - Usage kind.
#[must_use]
const fn usage_forbids_picture(u: &UsageKind) -> bool {
    matches!(
        u,
        UsageKind::FloatShort
            | UsageKind::FloatLong
            | UsageKind::FloatExtended
            | UsageKind::FloatDecimal16
            | UsageKind::FloatDecimal34
            | UsageKind::BinaryCharSigned
            | UsageKind::BinaryCharUnsigned
            | UsageKind::BinaryShortSigned
            | UsageKind::BinaryShortUnsigned
            | UsageKind::BinaryLongSigned
            | UsageKind::BinaryLongUnsigned
            | UsageKind::BinaryDoubleSigned
            | UsageKind::BinaryDoubleUnsigned
            | UsageKind::BinaryCLongSigned
            | UsageKind::BinaryCLongUnsigned
            | UsageKind::Index
            | UsageKind::Pointer
            | UsageKind::ProgramPointer
            | UsageKind::FunctionPointer
            | UsageKind::AsyncHandle
            | UsageKind::ObjectReference(_)
    )
}

/// Synthesizes a [`HirType`] from pre-`PICTURE` `COBOL-60` elementary clauses (`SIZE`, `CLASS`, `POINT LOCATION`, `SIGNED`, editing).
///
/// # Arguments
///
/// * `c60` - Parsed [`Cobol60ElementarySpec`].
/// * `clauses` - Enclosing [`ElementaryClauses`] (`USAGE`, `SIGN`, `JUSTIFIED`, `BLANK WHEN ZERO`).
/// * `dialect` - Active [`DialectConfig`].
/// * `sink` - Diagnostic sink.
#[must_use]
fn compile_cobol60_pictureless_spec(
    c60: &Cobol60ElementarySpec,
    clauses: &ElementaryClauses<'_>,
    dialect: &DialectConfig,
    sink: &mut DiagnosticSink,
) -> HirType {
    let Some(sz) = c60.size else {
        if clauses.usage.is_some_and(usage_forbids_picture) {
            return resolve_pictureless_usage(clauses.usage, clauses.entry_span, dialect, sink);
        }
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(clauses.entry_span),
            String::from("elementary data item requires a `SIZE` clause in COBOL-60"),
        ));
        return HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        };
    };
    if sz.count == 0 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(sz.span),
            String::from("`SIZE` clause must specify a positive integer count"),
        ));
        return HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        };
    }

    let is_comp_usage = clauses.usage.is_some_and(|u| {
        matches!(
            u,
            UsageKind::Binary
                | UsageKind::Comp5
                | UsageKind::PackedDecimal
                | UsageKind::Comp6
                | UsageKind::CompX
                | UsageKind::CompN
        )
    });
    let eff_class = c60.class.map_or_else(
        || {
            if c60.edit.is_some()
                || c60.point.is_some()
                || c60.sign == Cobol60SignPresence::Signed
                || sz.unit == Cobol60SizeUnit::Digits
                || is_comp_usage
            {
                Cobol60ClassKind::Numeric
            } else {
                Cobol60ClassKind::Alphanumeric
            }
        },
        |(k, _)| k,
    );
    let synth_pic = synthesize_cobol60_picture_string(sz.count, eff_class, c60, clauses.pic_ctx);
    let parsed = parse_picture_string(&synth_pic, sz.span, clauses.pic_ctx, dialect, sink);
    combine_picture_and_usage(parsed, sz.span, clauses, dialect, sink)
}

/// Synthesizes an equivalent canonical `PICTURE` string from pre-`PICTURE` `COBOL-60` clauses.
///
/// # Arguments
///
/// * `count` - Positive `SIZE` count (`>= 1`).
/// * `eff_class` - Effective [`Cobol60ClassKind`].
/// * `c60` - Parsed [`Cobol60ElementarySpec`].
/// * `pic_ctx` - Active [`PictureContext`] providing decimal-point and currency symbols.
#[must_use]
fn synthesize_cobol60_picture_string(
    count: u32,
    eff_class: Cobol60ClassKind,
    c60: &Cobol60ElementarySpec,
    pic_ctx: PictureContext,
) -> String {
    match eff_class {
        Cobol60ClassKind::Alphanumeric => format!("X({count})"),
        Cobol60ClassKind::Alphabetic => format!("A({count})"),
        Cobol60ClassKind::Numeric => {
            let cur = pic_ctx.currency_symbol;
            let dec_ch = match pic_ctx.decimal_point {
                DecimalPointKind::Period => '.',
                DecimalPointKind::Comma => ',',
            };
            let frac = match c60.point {
                Some(pt) if pt.direction == Cobol60PointDirection::Left => {
                    if pt.unit == Cobol60PointUnit::Bits {
                        (pt.count / 3).max(u32::from(pt.count > 0))
                    } else {
                        pt.count
                    }
                }
                _ => 0,
            };
            let right_p = match c60.point {
                Some(pt) if pt.direction == Cobol60PointDirection::Right => {
                    if pt.unit == Cobol60PointUnit::Bits {
                        (pt.count / 3).max(u32::from(pt.count > 0))
                    } else {
                        pt.count
                    }
                }
                _ => 0,
            };
            if let Some((edit_kind, _)) = c60.edit {
                let int_slots = count.saturating_sub(frac);
                return match edit_kind {
                    Cobol60EditKind::ZeroSuppress => {
                        if frac > 0 {
                            format!("Z({}){dec_ch}9({frac})", int_slots.max(1))
                        } else {
                            format!("Z({count})")
                        }
                    }
                    Cobol60EditKind::CheckProtect => {
                        if frac > 0 {
                            format!("*({}){dec_ch}9({frac})", int_slots.max(1))
                        } else {
                            format!("*({count})")
                        }
                    }
                    Cobol60EditKind::FloatDollarSign => {
                        let float_cnt = int_slots.max(1).saturating_add(1);
                        if frac > 0 {
                            format!("{cur}({float_cnt}){dec_ch}9({frac})")
                        } else {
                            format!("{cur}({})", count.saturating_add(1).max(2))
                        }
                    }
                    Cobol60EditKind::DollarSign => {
                        if frac > 0 {
                            format!("{cur}9({}){dec_ch}9({frac})", int_slots.max(1))
                        } else {
                            format!("{cur}9({count})")
                        }
                    }
                };
            }
            let sign_pfx = if c60.sign == Cobol60SignPresence::Signed {
                "S"
            } else {
                ""
            };
            if right_p > 0 {
                format!("{sign_pfx}9({count})P({right_p})")
            } else if frac == 0 {
                format!("{sign_pfx}9({count})")
            } else if frac < count {
                format!("{sign_pfx}9({})V9({frac})", count - frac)
            } else if frac == count {
                format!("{sign_pfx}V9({count})")
            } else {
                format!("{sign_pfx}VP({})9({count})", frac - count)
            }
        }
    }
}

/// Cross-checks `COBOL-61` optional `SIZE`, `CLASS`, `POINT LOCATION`, and `SIGNED` clauses against an explicit `PICTURE`.
///
/// # Arguments
///
/// * `c60` - Parsed [`Cobol60ElementarySpec`].
/// * `parsed` - Mutable [`ParsedPicture`] compiled from the item's `PICTURE` string.
/// * `pic_span` - Span of the `PICTURE` string.
/// * `sink` - Diagnostic sink receiving conflict diagnostics.
fn cross_check_cobol61_clauses_with_picture(
    c60: &Cobol60ElementarySpec,
    parsed: &mut ParsedPicture,
    pic_span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if let Some(sz) = c60.size {
        let expected = match sz.unit {
            Cobol60SizeUnit::Digits => parsed.digit_positions,
            Cobol60SizeUnit::Characters => parsed.display_len,
            Cobol60SizeUnit::Unspecified => {
                if parsed.kind == PictureFlavor::Numeric {
                    parsed.digit_positions
                } else {
                    parsed.display_len
                }
            }
        };
        if sz.count != expected {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(sz.span),
                format!(
                    "`SIZE` clause ({}) conflicts with `PICTURE` size ({expected})",
                    sz.count
                ),
            ));
        }
    }
    if let Some((cls, cls_sp)) = c60.class {
        let matches_cls = match cls {
            Cobol60ClassKind::Alphanumeric => matches!(
                parsed.kind,
                PictureFlavor::Alphanumeric | PictureFlavor::AlphanumericEdited
            ),
            Cobol60ClassKind::Alphabetic => parsed.kind == PictureFlavor::Alphabetic,
            Cobol60ClassKind::Numeric => matches!(
                parsed.kind,
                PictureFlavor::Numeric | PictureFlavor::NumericEdited
            ),
        };
        if !matches_cls {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(cls_sp),
                String::from("`CLASS` clause conflicts with `PICTURE` category"),
            ));
        }
    }
    if c60.sign == Cobol60SignPresence::Signed {
        if parsed.kind == PictureFlavor::Numeric {
            parsed.signed = Signedness::Signed;
        } else if parsed.kind != PictureFlavor::NumericEdited {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                c60.sign_span.or(Some(pic_span)),
                String::from("`SIGNED` clause requires a numeric item"),
            ));
        }
    }
    if let Some(pt) = c60.point {
        let pt_scale = match pt.direction {
            Cobol60PointDirection::Left => i16::try_from(pt.count).unwrap_or(0),
            Cobol60PointDirection::Right => -i16::try_from(pt.count).unwrap_or(0),
        };
        if parsed.scale == 0 {
            parsed.scale = pt_scale;
        } else if parsed.scale != pt_scale {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(pt.span),
                format!(
                    "`POINT LOCATION` scale ({pt_scale}) conflicts with `PICTURE` scale ({})",
                    parsed.scale
                ),
            ));
        }
    }
}

/// Unit tests for `PICTURE` parsing, `COMP-X`/`COMP-N` sizing, and clause compatibility diagnostics.
#[cfg(test)]
mod tests {
    use super::*;
    use coblang_common::{ByteLength, ByteOffset, ExpansionId, FileId};
    use coblang_diag::WarningPolicy;

    /// Fails the active test via division-by-zero trap if `cond` is `false`, without std macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Creates a synthetic test [`SourceSpan`].
    fn dummy_span() -> SourceSpan {
        SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(0),
            ByteLength::new(1),
            ExpansionId::ROOT,
        )
    }

    /// Compiles `(pic, usage, sign_clause, justified, blank_zero)` under `dialect` and returns `(HirType, Vec<String>)`.
    ///
    /// # Arguments
    ///
    /// * `pic` - Optional raw `PICTURE` string.
    /// * `usage` - Optional [`UsageKind`].
    /// * `sign_clause` - Optional [`SignClause`].
    /// * `justified` - [`JustificationMode`].
    /// * `blank_zero` - [`BlankWhenZeroMode`].
    /// * `dialect` - Active [`DialectConfig`].
    fn run_elem(
        pic: Option<&str>,
        usage: Option<&UsageKind>,
        sign_clause: Option<SignClause>,
        justified: JustificationMode,
        blank_zero: BlankWhenZeroMode,
        dialect: &DialectConfig,
    ) -> (HirType, Vec<String>) {
        let sp = dummy_span();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
        let clauses = ElementaryClauses {
            raw_pic: pic.map(|s| (s, sp)),
            usage,
            sign_clause,
            justified,
            blank_zero,
            pic_ctx: PictureContext::default(),
            entry_span: sp,
        };
        let ty = compile_elementary_type(&clauses, dialect, &mut sink);
        let msgs = sink
            .diagnostics()
            .iter()
            .map(|d| d.message.clone())
            .collect();
        (ty, msgs)
    }

    /// Exercises `SIGN`, `BLANK WHEN ZERO`, `COMP-X`/`COMP-N`, `BIT`, and incompatible `USAGE` combinations.
    #[test]
    fn clause_usage_and_comp_x_combinations() {
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let sc = SignClause {
            placement: SignPlacement::Leading,
            separation: SignSeparation::SeparateCharacter,
        };
        let (_, m1) = run_elem(
            Some("S9(4)"),
            Some(&UsageKind::Binary),
            Some(sc),
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m1.iter().any(|m| m.contains("USAGE DISPLAY")));

        let (_, m2) = run_elem(
            Some("***9.99"),
            None,
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::BlankWhenZero,
            &gnu,
        );
        must(m2.iter().any(|m| m.contains("cannot have `*`")));

        let (_, m3) = run_elem(
            Some("A(4)"),
            Some(&UsageKind::Binary),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m3.iter().any(|m| m.contains("not compatible")));

        let (_, m3_ok) = run_elem(
            Some("A(4)"),
            Some(&UsageKind::National),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m3_ok.is_empty());

        let (_, m4) = run_elem(
            Some("1(8)"),
            None,
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m4.iter().any(|m| m.contains("USAGE BIT")));

        let (_, m5) = run_elem(
            Some("X(20)"),
            Some(&UsageKind::CompX),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m5.iter().any(|m| m.contains("larger than 16 bytes")));

        let (_, m6) = run_elem(
            Some("X(8)"),
            Some(&UsageKind::CompN),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m6.is_empty());

        let (_, m7) = run_elem(
            Some("X(4)"),
            Some(&UsageKind::PackedDecimal),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m7.iter().any(|m| m.contains("not compatible")));

        let (_, m8) = run_elem(
            Some("S9(4)"),
            Some(&UsageKind::CompX),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m8.iter().any(|m| m.contains("ignoring sign")));

        let (_, m9) = run_elem(
            Some("S9(4)"),
            Some(&UsageKind::CompN),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(m9.is_empty());
    }

    /// Exercises `COMP-X`/`COMP-N` width tables across all `1..=38` digits and `1..=16` byte widths plus large vendor pictures.
    #[test]
    fn comp_x_tables_and_large_vendor_pictures() {
        for digits in 1_u8..=38 {
            let bw = compute_comp_x_numeric_byte_width(digits);
            must((1..=16).contains(&bw));
        }
        for bw in 1_u8..=16 {
            must(comp_x_alpha_digit_capacity(bw, CompXUsageVariant::CompX) >= 3);
            must(comp_x_alpha_digit_capacity(bw, CompXUsageVariant::CompN) >= 3);
        }
        must(try_parse_large_vendor_picture("").is_none());
        must(try_parse_large_vendor_picture("X").is_none());
        must(try_parse_large_vendor_picture("X[").is_none());
        must(try_parse_large_vendor_picture("X()").is_none());
        must(try_parse_large_vendor_picture("X(1A)").is_none());
        must(try_parse_large_vendor_picture("X(000)").is_none());
        must(try_parse_large_vendor_picture("X(12345678901)").is_none());
        must(try_parse_large_vendor_picture("9(100000)").is_none());
        must(try_parse_large_vendor_picture("X(100)").is_none());
        must(
            try_parse_large_vendor_picture("X(10000000)").map(|p| p.display_len)
                == Some(10_000_000),
        );
        must(
            try_parse_large_vendor_picture("A(100000)").map(|p| p.kind)
                == Some(PictureFlavor::Alphabetic),
        );
        must(
            try_parse_large_vendor_picture("N(100000)").map(|p| p.kind)
                == Some(PictureFlavor::National),
        );
        must(
            try_parse_large_vendor_picture("U(100000)").map(|p| p.kind)
                == Some(PictureFlavor::Utf8),
        );
        must(
            try_parse_large_vendor_picture("X(5000000000)").map(|p| p.display_len)
                == Some(u32::MAX),
        );
    }

    /// Exercises numeric-edited suppression/currency/sign ordering, control chars, flavors, and repetition edge cases.
    #[test]
    fn numeric_edited_ordering_and_repetition_edges() {
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let sp = dummy_span();
        for bad in [
            "X\x07X",
            "X\x7FX",
            "Z*Z",
            "*Z*",
            "$$ZZ.99",
            "$$**.99",
            "++--",
            "++$$",
            "+-9",
            "9$999",
            "9+++",
            "9$$$",
            "9$BB",
            "B$9",
            "B",
            "",
            "X(2)(3)",
            "X(2)(3",
            "(3)X",
            "(3",
            "X(00012345678901)",
            "X(65535)X(5)",
            "X(65535)Y",
            "PP.P",
            "9S9",
            "9V9V9",
        ] {
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
            let _ignored =
                parse_picture_string(bad, sp, PictureContext::default(), &gnu, &mut sink);
            must(sink.has_errors());
        }
        let (_, errs_39) = run_elem(
            Some("9(39)"),
            None,
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(!errs_39.is_empty());
        for valid in [
            "$$.ZZ", "$99", "NB", "AB", "A9B", "A9", "XX(3)", "AX(3)", "X(3)", "X(3)9", "PP99",
            "99PP", "VPP9", ".PP9", "99CR", "99DB", "9,9",
        ] {
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
            let _ignored =
                parse_picture_string(valid, sp, PictureContext::default(), &gnu, &mut sink);
            must(!sink.has_errors());
        }
        for more_bad in [
            "",
            "X\x07X",
            "9,9P",
            "99CRX",
            "99CX",
            "X(0)",
            "X(ABC)",
            "X(2",
            "X(00012345678901)",
            "999999999999999999999999999999999999999999999999999",
        ] {
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
            let _ignored = parse_picture_string(
                more_bad,
                sp,
                PictureContext {
                    decimal_point: DecimalPointKind::Comma,
                    currency_symbol: '$',
                    ..PictureContext::default()
                },
                &DialectConfig::for_dialect(Dialect::Cobol85),
                &mut sink,
            );
            must(sink.has_errors());
        }
    }

    /// Exercises `SIGN`, `JUSTIFIED`, and `BLANK WHEN ZERO` clause combinations in `compile_elementary_type`.
    #[test]
    fn elementary_sign_just_bwz_combinations() {
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        let sc = SignClause {
            placement: SignPlacement::Trailing,
            separation: SignSeparation::Embedded,
        };
        for (pic, u, s, j, b, d) in [
            (
                None,
                Some(&UsageKind::Pointer),
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &iso,
            ),
            (
                Some("X(4)"),
                Some(&UsageKind::Display),
                Some(sc),
                JustificationMode::JustifiedRight,
                BlankWhenZeroMode::BlankWhenZero,
                &gnu,
            ),
            (
                Some("S9(4)"),
                Some(&UsageKind::Display),
                Some(sc),
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &gnu,
            ),
            (
                Some("S9(4)"),
                Some(&UsageKind::Binary),
                Some(sc),
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &gnu,
            ),
            (
                Some("9(4)"),
                None,
                Some(sc),
                JustificationMode::JustifiedRight,
                BlankWhenZeroMode::BlankWhenZero,
                &iso,
            ),
            (
                Some("S9(4)"),
                None,
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::BlankWhenZero,
                &iso,
            ),
        ] {
            let _ignored = run_elem(pic, u, s, j, b, d);
        }
        for pic in ["N(2)", "NB", "U(2)", "1(4)", "AB", "A(2)", "Z9", "***9.99"] {
            let _ignored = run_elem(
                Some(pic),
                None,
                None,
                JustificationMode::JustifiedRight,
                BlankWhenZeroMode::BlankWhenZero,
                &gnu,
            );
        }
    }

    /// Exercises remaining `USAGE` arms in `validate_elementary_clause_pairs`, `combine_picture_and_usage`, and `resolve_numeric_storage`.
    #[test]
    fn full_elementary_usage_matrix_in_lib_instantiation() {
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        for u in [
            UsageKind::Display,
            UsageKind::National,
            UsageKind::Utf8,
            UsageKind::Binary,
            UsageKind::Comp5,
            UsageKind::CompX,
            UsageKind::CompN,
            UsageKind::PackedDecimal,
            UsageKind::Comp6,
            UsageKind::FloatShort,
            UsageKind::FloatLong,
            UsageKind::FloatExtended,
            UsageKind::FloatDecimal16,
            UsageKind::FloatDecimal34,
            UsageKind::BinaryCharSigned,
            UsageKind::BinaryLongSigned,
            UsageKind::Index,
            UsageKind::Pointer,
        ] {
            let _ignored = run_elem(
                Some("9(4)"),
                Some(&u),
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &gnu,
            );
            let _ignored = run_elem(
                Some("X(4)"),
                Some(&u),
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &iso,
            );
        }
    }

    /// Exercises pure floating-currency >38 positions, duplicate `CR`/`DB`, `$+99$-`, and nested `9((100))`.
    #[test]
    fn pure_floating_currency_and_deduplicated_picture_errors() {
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let (_, errs_float_cur) = run_elem(
            Some("$(44)"),
            None,
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(errs_float_cur.is_empty());

        for single_err_pic in ["9CRCR", "9DBDB", "$+99$-", "BBB+BB99", "9((100))", "9(ABC)"] {
            let (_, errs) = run_elem(
                Some(single_err_pic),
                None,
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &gnu,
            );
            must(errs.len() == 1);
        }
    }

    /// Exercises `NumericEdited` usage checks, signed `COMP-6`, `NoTrunc` binary, trailing fixed signs, and max-expansion edges.
    #[test]
    fn numeric_edited_usage_comp6_sign_and_trunc_branches() {
        let gnu = DialectConfig::for_dialect(Dialect::Cobol2014);
        let mut mf = DialectConfig::for_dialect(Dialect::MicroFocus);
        mf.binary_truncate = TruncationMode::NoTrunc;

        let (_, e_ne_bin) = run_elem(
            Some("Z9"),
            Some(&UsageKind::Binary),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(e_ne_bin.iter().any(|m| m.contains("USAGE DISPLAY")));
        let (_, e_ne_nat) = run_elem(
            Some("Z9"),
            Some(&UsageKind::National),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(e_ne_nat.is_empty());
        let (_, e_ne_disp) = run_elem(
            Some("Z9"),
            Some(&UsageKind::Display),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &mf,
        );
        must(e_ne_disp.is_empty());

        let (_, e_c6) = run_elem(
            Some("S9(4)"),
            Some(&UsageKind::Comp6),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        must(e_c6.iter().any(|m| m.contains("COMP-6")));

        let _ignored = run_elem(
            Some("9(4)"),
            Some(&UsageKind::Binary),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &gnu,
        );
        let _ignored = run_elem(
            Some("9(4)"),
            Some(&UsageKind::Binary),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &mf,
        );

        let sp = dummy_span();
        for pic in ["99+", "99-"] {
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
            let _ignored =
                parse_picture_string(pic, sp, PictureContext::default(), &gnu, &mut sink);
            must(!sink.has_errors());
        }
        for bad_pic in ["X()", "X(65534)X(5)", "99DX", "9-9", "X9P", "NX", "S9Z"] {
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
            let _ignored =
                parse_picture_string(bad_pic, sp, PictureContext::default(), &gnu, &mut sink);
            must(sink.has_errors());
        }
        let mut sink_ins = DiagnosticSink::new(WarningPolicy::new(), 50);
        let _ignored =
            parse_picture_string("9B0/", sp, PictureContext::default(), &gnu, &mut sink_ins);
        must(!sink_ins.has_errors());
    }

    /// Exercises pictureless `USAGE`s, `SIGN` clauses, and `BinarySizePolicy` width tables.
    #[test]
    fn pictureless_usages_signs_and_binary_size_policies() {
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        for u in [
            UsageKind::FloatShort,
            UsageKind::FloatLong,
            UsageKind::FloatExtended,
            UsageKind::FloatDecimal16,
            UsageKind::FloatDecimal34,
            UsageKind::Index,
            UsageKind::Pointer,
            UsageKind::ProgramPointer,
            UsageKind::FunctionPointer,
            UsageKind::ObjectReference(None),
            UsageKind::BinaryCharSigned,
            UsageKind::BinaryCharUnsigned,
            UsageKind::BinaryShortSigned,
            UsageKind::BinaryShortUnsigned,
            UsageKind::BinaryLongSigned,
            UsageKind::BinaryLongUnsigned,
            UsageKind::BinaryDoubleSigned,
            UsageKind::BinaryDoubleUnsigned,
            UsageKind::Display,
        ] {
            let _ignored = run_elem(
                None,
                Some(&u),
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &gnu,
            );
        }
        for pl in [SignPlacement::Leading, SignPlacement::Trailing] {
            for sep in [SignSeparation::Embedded, SignSeparation::SeparateCharacter] {
                let _ignored = run_elem(
                    Some("S99"),
                    None,
                    Some(SignClause {
                        placement: pl,
                        separation: sep,
                    }),
                    JustificationMode::StandardLeft,
                    BlankWhenZeroMode::Normal,
                    &gnu,
                );
            }
        }
        for pol in [
            BinarySizePolicy::TwoFourEight,
            BinarySizePolicy::OneTwoFourEight,
            BinarySizePolicy::OneToEight,
        ] {
            let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
            cfg.binary_size = pol;
            for pic in [
                "9(1)", "S9(1)", "9(3)", "9(5)", "9(7)", "S9(7)", "9(8)", "9(10)", "9(12)",
                "S9(12)", "9(13)", "9(15)", "9(18)", "9(25)",
            ] {
                let _ignored = run_elem(
                    Some(pic),
                    Some(&UsageKind::Binary),
                    None,
                    JustificationMode::StandardLeft,
                    BlankWhenZeroMode::Normal,
                    &cfg,
                );
            }
        }
    }

    /// Exercises `CurrencySymbolEntry` empty strings, `PictureContext::from_special_names` fallbacks/overflow,
    /// `ibmcomp`, `DisplayFormatMode::IsoStandard`, multi-byte currency insertion, and ISO 2023 `PICTURE L`.
    #[test]
    fn currency_context_ibmcomp_and_picture_l_closure() {
        let empty_cur = CurrencySymbolEntry::from_symbol_and_str('@', "");
        must(empty_cur.active_bytes() == b"@");

        let mut interner = SymbolInterner::new();
        let sym_euro = interner
            .intern("EUR")
            .unwrap_or(coblang_common::SymbolId::new(0));
        let sym_at = interner
            .intern("@")
            .unwrap_or(coblang_common::SymbolId::new(0));
        let mut sn_fb = SpecialNamesParagraph::default();
        sn_fb
            .currency_signs
            .push(coblang_syntax::ast::CurrencySignSpec {
                sign_literal: coblang_common::SymbolId::new(999_999),
                picture_symbol: None,
                picture_symbol_span: None,
                span: dummy_span(),
            });
        sn_fb
            .currency_signs
            .push(coblang_syntax::ast::CurrencySignSpec {
                sign_literal: sym_euro,
                picture_symbol: None,
                picture_symbol_span: None,
                span: dummy_span(),
            });
        must(PictureContext::from_special_names(&sn_fb, &interner).currency_count == 0);

        let mut multi_only_sn = SpecialNamesParagraph::default();
        multi_only_sn
            .currency_signs
            .push(coblang_syntax::ast::CurrencySignSpec {
                sign_literal: sym_euro,
                picture_symbol: None,
                picture_symbol_span: None,
                span: dummy_span(),
            });
        must(PictureContext::from_special_names(&multi_only_sn, &interner).currency_symbol == 'E');

        let mut sn_nine = SpecialNamesParagraph::default();
        sn_nine
            .currency_signs
            .push(coblang_syntax::ast::CurrencySignSpec {
                sign_literal: sym_euro,
                picture_symbol: Some(sym_at),
                picture_symbol_span: None,
                span: dummy_span(),
            });
        for ch in ["$", "#", "%", "&", "!", "?", "~", "^"] {
            let sym = interner
                .intern(ch)
                .unwrap_or(coblang_common::SymbolId::new(0));
            sn_nine
                .currency_signs
                .push(coblang_syntax::ast::CurrencySignSpec {
                    sign_literal: sym,
                    picture_symbol: Some(sym),
                    picture_symbol_span: None,
                    span: dummy_span(),
                });
        }
        let ctx_eight = PictureContext::from_special_names(&sn_nine, &interner);
        must(ctx_eight.currency_count == 8);
        exercise_ibmcomp_and_picture_l_unit_cases(ctx_eight);
    }

    /// Exercises `ibmcomp` binary widths, multi-byte currency insertion, and ISO 2023 `PICTURE L` dispositions.
    ///
    /// # Arguments
    ///
    /// * `ctx_eight` - Eight-currency [`PictureContext`] fixture.
    fn exercise_ibmcomp_and_picture_l_unit_cases(ctx_eight: PictureContext) {
        let mut cob23 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let _ignored = cob23.feature_rules.insert(
            coblang_diag::FeatureRuleKey::Ibmcomp,
            coblang_diag::FeatureDisposition::Ok,
        );
        for u in [
            UsageKind::BinaryDoubleSigned,
            UsageKind::BinaryDoubleUnsigned,
        ] {
            let _ignored = run_elem(
                None,
                Some(&u),
                None,
                JustificationMode::StandardLeft,
                BlankWhenZeroMode::Normal,
                &cob23,
            );
        }
        let _ignored = run_elem(
            Some("9(4)"),
            Some(&UsageKind::Binary),
            None,
            JustificationMode::StandardLeft,
            BlankWhenZeroMode::Normal,
            &cob23,
        );

        for pic in ["$@99", "B@99", "@@9", "9+9", "9-9", "+-9"] {
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
            let _ignored = parse_picture_string(pic, dummy_span(), ctx_eight, &cob23, &mut sink);
        }

        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        for disp in [
            coblang_diag::FeatureDisposition::Ok,
            coblang_diag::FeatureDisposition::Warning,
            coblang_diag::FeatureDisposition::Error,
        ] {
            let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
            let _ignored = dcfg
                .feature_rules
                .insert(coblang_diag::FeatureRuleKey::PictureL, disp);
            for (pic, u_opt) in [
                ("LX(4)", None),
                ("LX(4)", Some(&UsageKind::Display)),
                ("LX(4)", Some(&UsageKind::CompX)),
                ("XL", None),
                ("9L", None),
                ("L9", None),
            ] {
                let mut sink = DiagnosticSink::new(pol.clone(), 50);
                let clauses = ElementaryClauses {
                    raw_pic: Some((pic, dummy_span())),
                    usage: u_opt,
                    sign_clause: None,
                    justified: JustificationMode::StandardLeft,
                    blank_zero: BlankWhenZeroMode::Normal,
                    pic_ctx: PictureContext::default(),
                    entry_span: dummy_span(),
                };
                let _ignored = compile_elementary_type(&clauses, &dcfg, &mut sink);
            }
        }
        let cur_l_ctx = PictureContext {
            currency_symbol: 'L',
            currencies: [CurrencySymbolEntry::from_symbol_and_str('L', "L"); 8],
            currency_count: 1,
            ..PictureContext::default()
        };
        let mut sink_l = DiagnosticSink::new(pol, 20);
        let parsed_l = parse_picture_string("L99", dummy_span(), cur_l_ctx, &cob23, &mut sink_l);
        must(parsed_l.display_len == 3);
    }

    /// Exercises `COBOL-60`/`61` pictureless synthesis with `DECIMAL-POINT IS COMMA` and every
    /// `SIZE`/`CLASS`/`SIGNED`/`POINT LOCATION` cross-check branch in `picture.rs`.
    #[test]
    fn cobol60_comma_decimal_and_cobol61_cross_check_branches() {
        let sp = dummy_span();
        let d61 = DialectConfig::for_dialect(Dialect::Cobol61);
        let comma_ctx = PictureContext {
            decimal_point: DecimalPointKind::Comma,
            ..PictureContext::default()
        };
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let c60_comma = Cobol60ElementarySpec {
            size: Some(coblang_syntax::ast::Cobol60SizeClause {
                count: 4,
                unit: Cobol60SizeUnit::Digits,
                span: sp,
            }),
            class: None,
            point: Some(coblang_syntax::ast::Cobol60PointClause {
                direction: Cobol60PointDirection::Left,
                count: 2,
                unit: Cobol60PointUnit::Places,
                span: sp,
            }),
            sign: Cobol60SignPresence::Unspecified,
            sign_span: None,
            edit: Some((Cobol60EditKind::ZeroSuppress, sp)),
        };
        let comma_clauses = ElementaryClauses {
            raw_pic: None,
            usage: None,
            sign_clause: None,
            justified: JustificationMode::StandardLeft,
            blank_zero: BlankWhenZeroMode::Normal,
            pic_ctx: comma_ctx,
            entry_span: sp,
        };
        let _ignored =
            compile_elementary_type_with_cobol60(&comma_clauses, Some(&c60_comma), &d61, &mut sink);
        must(!sink.has_errors());
        verify_cobol61_cross_check_table(sp, &d61);
    }

    /// Runs a matrix of `SIZE`/`CLASS`/`SIGNED`/`POINT LOCATION` combinations against `PICTURE`.
    ///
    /// # Arguments
    ///
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `d61` - `COBOL-61` [`DialectConfig`].
    fn verify_cobol61_cross_check_table(sp: SourceSpan, d61: &DialectConfig) {
        for (pic, sz_unit, sz_cnt, cls, sgn, sgn_sp, pt_opt) in [
            (
                "99",
                Cobol60SizeUnit::Unspecified,
                2,
                Some(Cobol60ClassKind::Numeric),
                Cobol60SignPresence::Signed,
                Some(sp),
                None,
            ),
            (
                "XX",
                Cobol60SizeUnit::Unspecified,
                2,
                Some(Cobol60ClassKind::Alphanumeric),
                Cobol60SignPresence::Signed,
                None,
                None,
            ),
            (
                "XBX",
                Cobol60SizeUnit::Characters,
                3,
                Some(Cobol60ClassKind::Alphanumeric),
                Cobol60SignPresence::Unspecified,
                None,
                None,
            ),
            (
                "Z9",
                Cobol60SizeUnit::Characters,
                2,
                Some(Cobol60ClassKind::Numeric),
                Cobol60SignPresence::Signed,
                Some(sp),
                None,
            ),
            (
                "9V99",
                Cobol60SizeUnit::Digits,
                3,
                Some(Cobol60ClassKind::Alphabetic),
                Cobol60SignPresence::Unspecified,
                None,
                Some((Cobol60PointDirection::Left, 2)),
            ),
            (
                "99",
                Cobol60SizeUnit::Digits,
                2,
                Some(Cobol60ClassKind::Numeric),
                Cobol60SignPresence::Unspecified,
                None,
                Some((Cobol60PointDirection::Right, 1)),
            ),
            (
                "99P",
                Cobol60SizeUnit::Digits,
                2,
                None,
                Cobol60SignPresence::Unspecified,
                None,
                Some((Cobol60PointDirection::Right, 1)),
            ),
        ] {
            let spec = Cobol60ElementarySpec {
                size: Some(coblang_syntax::ast::Cobol60SizeClause {
                    count: sz_cnt,
                    unit: sz_unit,
                    span: sp,
                }),
                class: cls.map(|k| (k, sp)),
                point: pt_opt.map(
                    |(direction, count)| coblang_syntax::ast::Cobol60PointClause {
                        direction,
                        count,
                        unit: Cobol60PointUnit::Places,
                        span: sp,
                    },
                ),
                sign: sgn,
                sign_span: sgn_sp,
                edit: None,
            };
            let cl = ElementaryClauses {
                raw_pic: Some((pic, sp)),
                usage: None,
                sign_clause: None,
                justified: JustificationMode::StandardLeft,
                blank_zero: BlankWhenZeroMode::Normal,
                pic_ctx: PictureContext::default(),
                entry_span: sp,
            };
            let mut s = DiagnosticSink::new(WarningPolicy::new(), 50);
            let _ignored = compile_elementary_type_with_cobol60(&cl, Some(&spec), d61, &mut s);
        }
    }
}
