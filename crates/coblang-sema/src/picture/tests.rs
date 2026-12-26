//! Unit tests for `picture`.

use super::*;
use coblang_common::{ByteLength, ByteOffset, Dialect, ExpansionId, FileId};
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
    must(try_parse_large_vendor_picture("X(10000000)").map(|p| p.display_len) == Some(10_000_000));
    must(
        try_parse_large_vendor_picture("A(100000)").map(|p| p.kind)
            == Some(PictureFlavor::Alphabetic),
    );
    must(
        try_parse_large_vendor_picture("N(100000)").map(|p| p.kind)
            == Some(PictureFlavor::National),
    );
    must(try_parse_large_vendor_picture("U(100000)").map(|p| p.kind) == Some(PictureFlavor::Utf8));
    must(try_parse_large_vendor_picture("X(5000000000)").map(|p| p.display_len) == Some(u32::MAX));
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
        let _ignored = parse_picture_string(bad, sp, PictureContext::default(), &gnu, &mut sink);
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
        "$$.ZZ", "$99", "NB", "AB", "A9B", "A9", "XX(3)", "AX(3)", "X(3)", "X(3)9", "PP99", "99PP",
        "VPP9", ".PP9", "99CR", "99DB", "9,9",
    ] {
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
        let _ignored = parse_picture_string(valid, sp, PictureContext::default(), &gnu, &mut sink);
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
        let _ignored = parse_picture_string(pic, sp, PictureContext::default(), &gnu, &mut sink);
        must(!sink.has_errors());
    }
    for bad_pic in ["X()", "X(65534)X(5)", "99DX", "9-9", "X9P", "NX", "S9Z"] {
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let _ignored =
            parse_picture_string(bad_pic, sp, PictureContext::default(), &gnu, &mut sink);
        must(sink.has_errors());
    }
    let mut sink_ins = DiagnosticSink::new(WarningPolicy::new(), 50);
    let _ignored = parse_picture_string("9B0/", sp, PictureContext::default(), &gnu, &mut sink_ins);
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
            "9(1)", "S9(1)", "9(3)", "9(5)", "9(7)", "S9(7)", "9(8)", "9(10)", "9(12)", "S9(12)",
            "9(13)", "9(15)", "9(18)", "9(25)",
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
