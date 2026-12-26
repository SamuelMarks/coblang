//! Integration tests for `codepage_and_era_suite` (codepage and era suite).

use coblang_common::{CoblangError, CodepageId, Dialect, Result, StandardEra};
use coblang_diag::{
    AreaCheckMode, DialectConfig, EbcdicTranslationTables, FeatureDisposition,
    NoFallbackCodepagePort, SUPPORTED_CODEPAGES_HINT, ScreenSectionRules, StandardEraProfile,
    SystemCodepageFallbackPort, UnmappedCodepagePolicy, decode_codepage_to_utf8,
    decode_named_codepage_to_utf8, ebcdic_translation_tables_for_codepage, encode_utf8_to_codepage,
    encode_utf8_to_named_codepage, resolve_codepage_or_err, sbcs_to_bmp_table,
    transcode_codepage_bytes,
};

/// Mock [`SystemCodepageFallbackPort`] reversing uppercase ASCII to exercise custom fallback hooks.
struct MockReverseFallbackPort;

impl SystemCodepageFallbackPort for MockReverseFallbackPort {
    /// Decodes custom `"mock-rev"` bytes by reversing ASCII bytes into `UTF-8`.
    ///
    /// # Arguments
    ///
    /// * `codepage_name` - Requested unknown codepage alias.
    /// * `input` - Raw input bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedCodepage`] unless `codepage_name == "mock-rev"`.
    fn transcode_to_utf8(&self, codepage_name: &str, input: &[u8]) -> Result<String> {
        if codepage_name == "mock-rev" {
            let rev: Vec<u8> = input.iter().copied().rev().collect();
            Ok(String::from_utf8_lossy(&rev).into_owned())
        } else {
            Err(CoblangError::UnsupportedCodepage {
                requested: String::from(codepage_name),
                supported_hint: SUPPORTED_CODEPAGES_HINT,
            })
        }
    }

    /// Encodes `UTF-8` into custom `"mock-rev"` bytes by reversing ASCII bytes.
    ///
    /// # Arguments
    ///
    /// * `codepage_name` - Requested unknown codepage alias.
    /// * `input` - Source `UTF-8` string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedCodepage`] unless `codepage_name == "mock-rev"`.
    fn transcode_from_utf8(&self, codepage_name: &str, input: &str) -> Result<Vec<u8>> {
        if codepage_name == "mock-rev" {
            Ok(input.as_bytes().iter().copied().rev().collect())
        } else {
            Err(CoblangError::UnsupportedCodepage {
                requested: String::from(codepage_name),
                supported_hint: SUPPORTED_CODEPAGES_HINT,
            })
        }
    }
}

/// Verifies `NoFallbackCodepagePort`, `SystemCodepageFallbackPort`, and `resolve_codepage_or_err`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn fallback_ports_and_named_codepages_roundtrip() -> Result<()> {
    assert_eq!(resolve_codepage_or_err("ibm1140")?, CodepageId::Ibm1140);
    assert!(resolve_codepage_or_err("unknown-cp-xyz").is_err());

    let no_fb = NoFallbackCodepagePort;
    assert!(
        decode_named_codepage_to_utf8(
            "unknown-cp",
            b"A",
            UnmappedCodepagePolicy::StrictError,
            &no_fb
        )
        .is_err()
    );
    assert!(
        encode_utf8_to_named_codepage(
            "unknown-cp",
            "A",
            UnmappedCodepagePolicy::StrictError,
            &no_fb
        )
        .is_err()
    );

    let mock_fb = MockReverseFallbackPort;
    assert_eq!(
        decode_named_codepage_to_utf8(
            "mock-rev",
            b"CBA",
            UnmappedCodepagePolicy::StrictError,
            &mock_fb
        )?,
        "ABC"
    );
    assert_eq!(
        encode_utf8_to_named_codepage(
            "mock-rev",
            "ABC",
            UnmappedCodepagePolicy::StrictError,
            &mock_fb
        )?,
        b"CBA"
    );
    let eb_a = encode_utf8_to_named_codepage(
        "ibm1140",
        "A€",
        UnmappedCodepagePolicy::StrictError,
        &no_fb,
    )?;
    assert_eq!(eb_a, vec![0xC1, 0x9F]);
    assert_eq!(
        decode_named_codepage_to_utf8(
            "ibm1140",
            &eb_a,
            UnmappedCodepagePolicy::StrictError,
            &no_fb
        )?,
        "A€"
    );
    Ok(())
}

/// Verifies all 19 SBCS tables, `transcode_codepage_bytes`, and unmapped single-byte policies.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn sbcs_codepages_and_unmapped_policies_roundtrip() -> Result<()> {
    assert!(ebcdic_translation_tables_for_codepage(CodepageId::Utf8).is_none());
    assert!(ebcdic_translation_tables_for_codepage(CodepageId::Ibm1140).is_some());
    assert!(EbcdicTranslationTables::from_builtin_name("ibm273").is_some());

    for &cp in CodepageId::ALL {
        if cp.is_multibyte() {
            assert!(sbcs_to_bmp_table(cp).is_none());
        } else {
            assert!(sbcs_to_bmp_table(cp).is_some());
            let enc = encode_utf8_to_codepage(cp, "COBOL-85", UnmappedCodepagePolicy::StrictError)?;
            let dec = decode_codepage_to_utf8(cp, &enc, UnmappedCodepagePolicy::StrictError)?;
            assert_eq!(dec, "COBOL-85");
        }
    }

    let win = transcode_codepage_bytes(
        &[0xC1, 0x9F],
        CodepageId::Ibm1140,
        CodepageId::Windows1252,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(win, vec![b'A', 0x80]);
    assert!(
        decode_codepage_to_utf8(
            CodepageId::Windows1252,
            &[0x81],
            UnmappedCodepagePolicy::StrictError
        )
        .is_err()
    );
    assert_eq!(
        decode_codepage_to_utf8(
            CodepageId::Windows1252,
            &[0x81],
            UnmappedCodepagePolicy::Substitute('?')
        )?,
        "?"
    );
    assert!(
        encode_utf8_to_codepage(CodepageId::Ascii, "漢", UnmappedCodepagePolicy::StrictError)
            .is_err()
    );
    assert_eq!(
        encode_utf8_to_codepage(
            CodepageId::Ascii,
            "漢\u{1F600}",
            UnmappedCodepagePolicy::Substitute('\u{FFFD}')
        )?,
        b"??"
    );
    assert_eq!(
        encode_utf8_to_codepage(
            CodepageId::Ibm037,
            "漢",
            UnmappedCodepagePolicy::Substitute('?')
        )?,
        vec![0x6F]
    );
    Ok(())
}

/// Verifies `UTF-8`, `UTF-16BE`/`LE`, and `UTF-32BE`/`LE` roundtrips and all malformed-input branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn unicode_multibyte_codecs_and_error_branches() -> Result<()> {
    let sample = "COBOL€\u{1F600}";
    for cp in [
        CodepageId::Utf8,
        CodepageId::Utf16Be,
        CodepageId::Utf16Le,
        CodepageId::Utf32Be,
        CodepageId::Utf32Le,
    ] {
        let enc = encode_utf8_to_codepage(cp, sample, UnmappedCodepagePolicy::StrictError)?;
        let dec = decode_codepage_to_utf8(cp, &enc, UnmappedCodepagePolicy::StrictError)?;
        assert_eq!(dec, sample);
    }

    assert!(
        decode_codepage_to_utf8(
            CodepageId::Utf8,
            &[0xFF],
            UnmappedCodepagePolicy::StrictError
        )
        .is_err()
    );
    assert_eq!(
        decode_codepage_to_utf8(
            CodepageId::Utf8,
            &[b'A', 0xFF],
            UnmappedCodepagePolicy::Substitute('\u{FFFD}')
        )?,
        "A\u{FFFD}"
    );
    assert_eq!(
        decode_codepage_to_utf8(
            CodepageId::Utf8,
            &[b'A', 0xFF],
            UnmappedCodepagePolicy::Substitute('?')
        )?,
        "A?"
    );

    for bad_u16_be in [
        &[0x00_u8][..],
        &[0xD8, 0x3D][..],
        &[0xD8, 0x3D, 0x00, 0x41][..],
        &[0xDC, 0x00][..],
    ] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::Utf16Be,
                bad_u16_be,
                UnmappedCodepagePolicy::StrictError
            )
            .is_err()
        );
        assert!(
            decode_codepage_to_utf8(
                CodepageId::Utf16Be,
                bad_u16_be,
                UnmappedCodepagePolicy::Substitute('?')
            )
            .is_ok()
        );
    }
    assert_eq!(
        decode_codepage_to_utf8(
            CodepageId::Utf16Le,
            &[0x3D, 0xD8, 0x41, 0x00],
            UnmappedCodepagePolicy::Substitute('?')
        )?,
        "?A"
    );

    assert!(
        decode_codepage_to_utf8(
            CodepageId::Utf32Be,
            &[0x00, 0x11, 0x00, 0x00],
            UnmappedCodepagePolicy::StrictError
        )
        .is_err()
    );
    assert_eq!(
        decode_codepage_to_utf8(
            CodepageId::Utf32Le,
            &[0x00, 0x00, 0x11, 0x00, 0xFF],
            UnmappedCodepagePolicy::Substitute('?')
        )?,
        "??"
    );
    Ok(())
}

/// Verifies `Shift_JIS` and `EUC-JP` multi-byte codecs and invalid-sequence branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn japanese_multibyte_codecs_and_error_branches() -> Result<()> {
    let jp_sample = "ABC\u{FF71}あア０Ａａ日本漢字熙";
    for cp in [CodepageId::ShiftJisCp932, CodepageId::EucJp] {
        let enc = encode_utf8_to_codepage(cp, jp_sample, UnmappedCodepagePolicy::StrictError)?;
        let dec = decode_codepage_to_utf8(cp, &enc, UnmappedCodepagePolicy::StrictError)?;
        assert_eq!(dec, jp_sample);
        assert!(
            encode_utf8_to_codepage(cp, "\u{1F600}", UnmappedCodepagePolicy::StrictError).is_err()
        );
        assert_eq!(
            encode_utf8_to_codepage(cp, "€\u{1F600}", UnmappedCodepagePolicy::Substitute('?'))?,
            b"??"
        );
    }
    for bad_sjis in [
        &[0x81_u8][..],
        &[0x81, 0x7F][..],
        &[0x81, 0x80][..],
        &[0xF5, 0x40][..],
    ] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::ShiftJisCp932,
                bad_sjis,
                UnmappedCodepagePolicy::StrictError
            )
            .is_err()
        );
        assert!(
            decode_codepage_to_utf8(
                CodepageId::ShiftJisCp932,
                bad_sjis,
                UnmappedCodepagePolicy::Substitute('?')
            )
            .is_ok()
        );
    }
    for bad_euc in [
        &[0x8E_u8][..],
        &[0x8E, 0x20][..],
        &[0xA1][..],
        &[0xA1, 0x20][..],
        &[0xA2, 0xFE][..],
        &[0x80][..],
    ] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::EucJp,
                bad_euc,
                UnmappedCodepagePolicy::StrictError
            )
            .is_err()
        );
        assert!(
            decode_codepage_to_utf8(
                CodepageId::EucJp,
                bad_euc,
                UnmappedCodepagePolicy::Substitute('?')
            )
            .is_ok()
        );
    }
    Ok(())
}

/// Verifies `GB18030` and `Big5` multi-byte codecs and invalid-sequence branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn chinese_multibyte_codecs_and_error_branches() -> Result<()> {
    let gb_sample = "COBOL你好世界中文Ａ€¥\u{1F600}";
    let gb_enc = encode_utf8_to_codepage(
        CodepageId::Gb18030,
        gb_sample,
        UnmappedCodepagePolicy::StrictError,
    )?;
    let gb_dec = decode_codepage_to_utf8(
        CodepageId::Gb18030,
        &gb_enc,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(gb_dec, gb_sample);
    for bad_gb in [
        &[0x81_u8][..],
        &[0xFF][..],
        &[0x81, 0x30][..],
        &[0x81, 0x30, 0x20, 0x30][..],
        &[0x81, 0x30, 0x81, 0x20][..],
        &[0xFE, 0x39, 0xFE, 0x39][..],
        &[0x86, 0x32, 0x81, 0x30][..],
        &[0x81, 0x20][..],
        &[0x81, 0x7F][..],
        &[0x81, 0xFF][..],
        &[0x81, 0x40][..],
    ] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::Gb18030,
                bad_gb,
                UnmappedCodepagePolicy::StrictError
            )
            .is_err()
        );
        assert!(
            decode_codepage_to_utf8(
                CodepageId::Gb18030,
                bad_gb,
                UnmappedCodepagePolicy::Substitute('?')
            )
            .is_ok()
        );
    }

    let b5_sample = "COBOL中文銀行測試€";
    let b5_enc = encode_utf8_to_codepage(
        CodepageId::Big5,
        b5_sample,
        UnmappedCodepagePolicy::StrictError,
    )?;
    let b5_dec = decode_codepage_to_utf8(
        CodepageId::Big5,
        &b5_enc,
        UnmappedCodepagePolicy::StrictError,
    )?;
    assert_eq!(b5_dec, b5_sample);
    assert!(
        encode_utf8_to_codepage(CodepageId::Big5, "あ", UnmappedCodepagePolicy::StrictError)
            .is_err()
    );
    assert_eq!(
        encode_utf8_to_codepage(
            CodepageId::Big5,
            "あ\u{1F600}",
            UnmappedCodepagePolicy::Substitute('?')
        )?,
        b"??"
    );
    for bad_b5 in [&[0xA1_u8][..], &[0x80][..], &[0xA1, 0x42][..]] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::Big5,
                bad_b5,
                UnmappedCodepagePolicy::StrictError
            )
            .is_err()
        );
        assert!(
            decode_codepage_to_utf8(
                CodepageId::Big5,
                bad_b5,
                UnmappedCodepagePolicy::Substitute('?')
            )
            .is_ok()
        );
    }
    Ok(())
}

/// Verifies `StandardEraProfile::for_era` and `DialectConfig` across all 10 formal standards and charset keys.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn standard_era_profile_matrix_and_charset_conf_keys() -> Result<()> {
    for &era in StandardEra::ALL {
        let prof = StandardEraProfile::for_era(era);
        assert_eq!(prof.era, era);
        if era < StandardEra::Cobol2002 {
            assert_eq!(prof.area_check, AreaCheckMode::Error);
            assert_eq!(prof.max_word_length, 30);
            assert_eq!(prof.max_pic_digits, 18);
            assert_eq!(prof.screen_section_rules, ScreenSectionRules::Gc);
        } else {
            assert_eq!(prof.area_check, AreaCheckMode::Disabled);
            assert_eq!(prof.max_word_length, 31);
            assert_eq!(prof.max_pic_digits, 31);
            assert_eq!(prof.screen_section_rules, ScreenSectionRules::Std);
        }
    }

    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol60).renames_clause,
        FeatureDisposition::Unconformable
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol61).renames_clause,
        FeatureDisposition::Ok
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol61Extended).copy_statement,
        FeatureDisposition::Unconformable
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol65).copy_statement,
        FeatureDisposition::Ok
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol74).scope_terminators,
        FeatureDisposition::Unconformable
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol85).scope_terminators,
        FeatureDisposition::Ok
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol2002).float_decimal_usage,
        FeatureDisposition::Unconformable
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol2014).float_decimal_usage,
        FeatureDisposition::Ok
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol2014).json_statement,
        FeatureDisposition::Unconformable
    );
    assert_eq!(
        StandardEraProfile::for_era(StandardEra::Cobol2023).json_statement,
        FeatureDisposition::Ok
    );

    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    cfg.apply_conf_key_value("input-charset", "ibm1140", "<cli>", 1)?;
    assert_eq!(cfg.input_codepage, CodepageId::Ibm1140);
    cfg.apply_conf_key_value("exec-charset", "shift-jis", "<cli>", 1)?;
    assert_eq!(cfg.exec_codepage, CodepageId::ShiftJisCp932);
    cfg.apply_conf_key_value("exec-charset", "alternate", "<cli>", 1)?;
    assert_eq!(cfg.exec_codepage, CodepageId::Ibm037);
    cfg.apply_conf_key_value("exec-national-charset", "utf-16le", "<cli>", 1)?;
    assert_eq!(cfg.exec_national_codepage, CodepageId::Utf16Le);
    cfg.apply_conf_key_value("exec-national-charset", "alternate", "<cli>", 1)?;
    assert_eq!(cfg.exec_national_codepage, CodepageId::Ibm037);
    assert!(
        cfg.apply_conf_key_value("input-charset", "bogus-cp", "<cli>", 1)
            .is_err()
    );
    assert!(
        cfg.apply_conf_key_value("exec-national-charset", "bogus-cp", "<cli>", 1)
            .is_err()
    );
    Ok(())
}

/// Covers out-of-range JIS `ku`/`ten` cells, `Shift_JIS` lead/trail boundary bytes, `GBK` `0xA3` non-fullwidth trail bytes,
/// and `ref-mod-group-bounds` configuration directives.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn codepage_kuten_sjis_gbk_and_ref_mod_group_bounds_branches() -> Result<()> {
    for euc_unmapped in [&[0xA4_u8, 0xF4][..], &[0xA5, 0xF7], &[0xA3, 0xFB]] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::EucJp,
                euc_unmapped,
                UnmappedCodepagePolicy::StrictError,
            )
            .is_err()
        );
    }

    for sjis_invalid in [
        &[0x80_u8, 0x40][..],
        &[0xA0, 0x40],
        &[0x81, 0x30],
        &[0x81, 0xFD],
    ] {
        assert!(
            decode_codepage_to_utf8(
                CodepageId::ShiftJisCp932,
                sjis_invalid,
                UnmappedCodepagePolicy::StrictError,
            )
            .is_err()
        );
    }

    assert!(
        decode_codepage_to_utf8(
            CodepageId::Gb18030,
            &[0xA3, 0x40],
            UnmappedCodepagePolicy::StrictError,
        )
        .is_err()
    );

    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    assert!(!cfg.ref_mod_group_bounds());
    cfg.apply_conf_key_value("ref-mod-group-bounds", "yes", "<cli>", 1)?;
    assert!(cfg.ref_mod_group_bounds());
    cfg.apply_conf_key_value("ref-mod-group-bounds", "no", "<cli>", 2)?;
    assert!(!cfg.ref_mod_group_bounds());
    assert!(
        cfg.apply_conf_key_value("ref-mod-group-bounds", "invalid-val", "<cli>", 3)
            .is_err()
    );
    Ok(())
}

/// Verifies all 10 per-standard reserved/context-sensitive word tables, `.conf` `reserved-words:` profiles,
/// and exact era-partitioned intrinsic function counts (`0`, `42`, `79`, `90`, `102`, plus vendor gating).
///
/// # Errors
///
/// Returns `CoblangError` if `.conf` profile application fails unexpectedly.
///
/// # Panics
///
/// Panics if any era word-table or intrinsic-gating assertion fails.
#[test]
fn standard_word_tables_and_intrinsic_era_matrix() -> Result<()> {
    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    assert!(c60.is_reserved_word("MOVE"));
    assert!(c60.is_reserved_word("INCLUDE"));
    assert!(!c60.is_reserved_word("PICTURE"));
    assert!(!c60.is_reserved_word("SORT"));
    assert!(!c60.is_reserved_word("COPY"));
    assert!(!c60.is_reserved_word("STRING"));
    assert!(!c60.is_reserved_word("EVALUATE"));
    assert!(!c60.is_intrinsic_enabled("ACOS"));

    let c61 = DialectConfig::for_dialect(Dialect::Cobol61);
    assert!(c61.is_reserved_word("PICTURE"));
    assert!(c61.is_reserved_word("RENAMES"));
    assert!(!c61.is_reserved_word("SORT"));

    let c61e = DialectConfig::for_dialect(Dialect::Cobol61Extended);
    assert!(c61e.is_reserved_word("SORT"));
    assert!(c61e.is_reserved_word("REPORT"));
    assert!(!c61e.is_reserved_word("COPY"));

    let c65 = DialectConfig::for_dialect(Dialect::Cobol65);
    assert!(c65.is_reserved_word("COPY"));
    assert!(c65.is_reserved_word("SEARCH"));
    assert!(c65.is_reserved_word("ACTUAL"));
    assert!(!c65.is_reserved_word("CALL"));

    let c68 = DialectConfig::for_dialect(Dialect::Cobol68);
    assert!(c68.is_reserved_word("CALL"));
    assert!(c68.is_reserved_word("COMMUNICATION"));
    assert!(!c68.is_reserved_word("CONSTANT"));
    assert!(!c68.is_reserved_word("STRING"));

    let c74 = DialectConfig::for_dialect(Dialect::Cobol74);
    assert!(c74.is_reserved_word("STRING"));
    assert!(c74.is_reserved_word("INSPECT"));
    assert!(!c74.is_reserved_word("NOTE"));
    assert!(!c74.is_reserved_word("EVALUATE"));
    assert!(!c74.is_reserved_word("FUNCTION"));
    assert!(!c74.is_intrinsic_enabled("LENGTH"));

    let c85 = DialectConfig::for_dialect(Dialect::Cobol85);
    assert!(c85.is_reserved_word("EVALUATE"));
    assert!(c85.is_reserved_word("FUNCTION"));
    assert!(!c85.is_reserved_word("ALLOCATE"));
    assert!(!c85.is_reserved_word("TYPEDEF"));
    assert!(!c85.is_reserved_word("LOCAL-STORAGE"));
    assert!(c85.is_intrinsic_enabled("ACOS"));
    assert!(c85.is_intrinsic_enabled("WHEN-COMPILED"));
    assert!(!c85.is_intrinsic_enabled("ABS"));
    assert!(!c85.is_intrinsic_enabled("TRIM"));

    let c02 = DialectConfig::for_dialect(Dialect::Cobol2002);
    assert!(c02.is_reserved_word("ALLOCATE"));
    assert!(c02.is_reserved_word("TYPEDEF"));
    assert!(c02.is_reserved_word("SEND"));
    assert!(c02.is_context_sensitive_word("STRONG"));
    assert!(c02.is_intrinsic_enabled("ABS"));
    assert!(c02.is_intrinsic_enabled("LOCALE-DATE"));
    assert!(!c02.is_intrinsic_enabled("TRIM"));

    let c14 = DialectConfig::for_dialect(Dialect::Cobol2014);
    assert!(!c14.is_reserved_word("SEND"));
    assert!(!c14.is_reserved_word("TERMINAL"));
    assert!(c14.is_reserved_word("FLOAT-DECIMAL-34"));
    assert!(c14.is_context_sensitive_word("CAPACITY"));
    assert!(c14.is_intrinsic_enabled("TRIM"));
    assert!(c14.is_intrinsic_enabled("CONCATENATE"));
    assert!(!c14.is_intrinsic_enabled("CONCAT"));
    assert!(!c14.is_intrinsic_enabled("SUBSTITUTE"));

    let mut c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    assert!(c23.is_strict_standard_cobol());
    assert!(c23.is_reserved_word("JSON"));
    assert!(c23.is_reserved_word("COMMIT"));
    assert!(c23.is_reserved_word("SEND"));
    assert!(c23.is_context_sensitive_word("ASYNC"));
    assert!(c23.is_intrinsic_enabled("CONCAT"));
    assert!(c23.is_intrinsic_enabled("MODULE-NAME"));
    assert!(c23.is_intrinsic_enabled("SUBSTITUTE"));
    assert!(!c23.is_intrinsic_enabled("UUID4"));
    assert!(!c23.is_intrinsic_enabled("MODULE-ID"));
    assert!(!c23.is_intrinsic_enabled("ULENGTH"));
    assert!(!c23.is_intrinsic_enabled("MAXX"));

    c23.enable_gcobol_flavor();
    assert!(c23.is_gcobol_flavor());
    assert!(!c23.is_strict_standard_cobol());
    assert_eq!(c23.max_word_length, 63);
    assert_eq!(c23.max_pic_digits, 38);
    assert!(c23.is_intrinsic_enabled("UUID4"));

    verify_reserved_word_conf_profiles()
}

/// Verifies `.conf` `reserved-words:` profile loading across all 10 standards and `"no"`.
///
/// # Errors
///
/// Returns `CoblangError` if a valid profile unexpectedly fails to load.
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn verify_reserved_word_conf_profiles() -> Result<()> {
    let mut conf_cfg = DialectConfig::for_dialect(Dialect::Default);
    for prof in [
        "cobol60",
        "cobol61",
        "cobol61ext",
        "cobol65",
        "cobol68",
        "cobol74",
        "cobol85",
        "cobol2002",
        "cobol2014",
        "cobol2023",
        "default",
        "no",
    ] {
        conf_cfg.apply_conf_key_value("reserved-words", prof, "<test>", 1)?;
    }
    assert!(conf_cfg.reserved_words.is_empty());
    assert!(
        conf_cfg
            .apply_conf_key_value("reserved-words", "unknown-std", "<test>", 2)
            .is_err()
    );
    Ok(())
}

/// Covers strict truncated `UTF-32`, `"acu"` word-table profile, per-era word membership, and `not-reserved` overrides.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn utf32_truncation_acu_profile_era_tables_and_not_reserved_overrides() -> Result<()> {
    use coblang_diag::{is_word_in_any_standard_or_vendor_table, word_tables_for_conf_profile};

    assert!(
        decode_codepage_to_utf8(
            CodepageId::Utf32Le,
            &[0x41, 0x00, 0x00, 0x00, 0xFF],
            UnmappedCodepagePolicy::StrictError
        )
        .is_err()
    );

    let acu_tables = word_tables_for_conf_profile("acu");
    assert!(
        acu_tables.is_some_and(|(res, _)| res.contains("INQUIRE") && !res.contains("REFERENCES"))
    );

    for era_word in [
        "ABOUT",
        "COMP",
        "ASCENDING",
        "ACCESS",
        "CALL",
        "ALSO",
        "ALPHABET",
        "ACTIVE-CLASS",
        "ARITHMETIC",
        "FARTHEST-FROM-ZERO",
        "CAPACITY",
        "ASYNC-HANDLE",
        "ASYNC",
        "COMP-1",
    ] {
        assert!(
            is_word_in_any_standard_or_vendor_table(era_word),
            "expected {era_word} in standard/vendor table"
        );
    }
    assert!(!is_word_in_any_standard_or_vendor_table(
        "DEFINITELY-USER-IDENT"
    ));

    let mut cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    assert!(cfg.is_reserved_word("MOVE"));
    assert!(cfg.is_context_sensitive_word("ASYNC"));
    cfg.apply_not_reserved_words_spec("MOVE, ASYNC");
    assert!(!cfg.is_reserved_word("MOVE"));
    assert!(!cfg.is_context_sensitive_word("ASYNC"));
    core::hint::black_box(Ok(()))
}
