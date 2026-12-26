//! Split test slice `part2` for `xml_json_suite`.

use super::*;

/// Verifies strict RFC 8259 `parse_json_document` grammar, escapes, surrogate pairs, and syntax errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn rfc8259_document_parser_grammar_and_errors() -> Result<()> {
    let doc = parse_json_document(concat!(
        " { \u{0022}n\u{0022}: null, \u{0022}t\u{0022}: true, \u{0022}f\u{0022}: false, ",
        "\u{0022}nums\u{0022}: [0, -0.5, 42, 1.25e+2, 5E-2], ",
        "\u{0022}empty_arr\u{0022}: [], \u{0022}empty_obj\u{0022}: {}, ",
        "\u{0022}esc\u{0022}: \u{0022}\u{005C}\u{0022}\u{005C}\u{005C}\u{005C}/\u{005C}b\u{005C}f\u{005C}n\u{005C}r\u{005C}t\u{005C}u0041\u{005C}uD83D\u{005C}uDE00\u{0022} } "
    ))?;
    assert!(matches!(doc, JsonValue::Object(_)));

    let invalid_json_samples = [
        "",
        "   ",
        "true false",
        "nul",
        "tru",
        "fals",
        "@",
        "[1 2]",
        "[1,]",
        concat!("{1", ":2}"),
        "{\u{0022}a\u{0022} 1}",
        "{\u{0022}a\u{0022}:1 \u{0022}b\u{0022}:2}",
        "{\u{0022}a\u{0022}:1,}",
        "{\u{0022}unterm_key",
        "{\u{0022}a\u{0022}:@}",
        "\u{0022}unterminated",
        "\u{0022}\u{0001}\u{0022}",
        "\u{0022}\u{005C}",
        "\u{0022}\u{005C}q\u{0022}",
        "\u{0022}\u{005C}u12\u{0022}",
        "\u{0022}\u{005C}uZZZZ\u{0022}",
        "\u{0022}\u{005C}uD83D\u{0022}",
        "\u{0022}\u{005C}uD83D\u{005C}uZZZZ\u{0022}",
        "\u{0022}\u{005C}uD83D\u{005C}u0041\u{0022}",
        "\u{0022}\u{005C}uDC00\u{0022}",
        "-",
        "01",
        "1.",
        "1e",
        "1e+",
    ];
    for bad in invalid_json_samples {
        assert!(
            parse_json_document(bad).is_err(),
            "expected RFC 8259 error for: {bad:?}"
        );
    }
    Ok(())
}

/// Verifies `JSON PARSE` mapping, `NAME OF` / `OMITTED`, `SUPPRESS`, `CONVERTING`, `WITH DETAIL`, and truncation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn json_parse_mapping_and_detail_warnings() -> Result<()> {
    let mut target = build_client_target()?;
    let opts = JsonParseOptions::default()
        .with_detail_mode(JsonDetailMode::WithDetail)
        .with_name_mapping(NameMapping::new(
            fname("NAME")?,
            NameOverride::try_rename("fullName")?,
        ))
        .with_name_mapping(NameMapping::new(fname("FLAT-GRP")?, NameOverride::Omitted))
        .with_name_mapping(NameMapping::new(
            fname("INNER-FLAT")?,
            NameOverride::Omitted,
        ))
        .with_name_mapping(NameMapping::new(
            fname("ZIP")?,
            NameOverride::try_rename("postalCode")?,
        ))
        .with_suppressed_field(fname("SECRET")?)
        .with_boolean_mapping(JsonBooleanMapping::yes_no(fname("VIP")?))
        .with_boolean_mapping(JsonBooleanMapping::yes_no(fname("FROZEN")?));

    let payload = concat!(
        "{\u{0022}CLIENT\u{0022}:{",
        "\u{0022}fullName\u{0022}:\u{0022}Alexander\u{0022},",
        "\u{0022}AGE\u{0022}:\u{0022}-2.5e1\u{0022},",
        "\u{0022}RATE\u{0022}:1.234E1,",
        "\u{0022}TINY\u{0022}:5e-2,",
        "\u{0022}HUGE\u{0022}:3e2,",
        "\u{0022}VIP\u{0022}:true,",
        "\u{0022}FROZEN\u{0022}:false,",
        "\u{0022}UNTOUCHED\u{0022}:null,",
        "\u{0022}SECRET\u{0022}:\u{0022}HACK\u{0022},",
        "\u{0022}NUM-AS-STR\u{0022}:99,",
        "\u{0022}BOOL-AS-STR\u{0022}:true,",
        "\u{0022}BOOL-F-STR\u{0022}:false,",
        "\u{0022}CITY\u{0022}:\u{0022}Paris\u{0022},",
        "\u{0022}postalCode\u{0022}:\u{0022}75001\u{0022},",
        "\u{0022}SCORES\u{0022}:[10,20,30],",
        "\u{0022}EXTRA\u{0022}:1",
        "},\u{0022}TOP-EXTRA\u{0022}:2}"
    );

    let out = json_parse(payload, &mut target, &opts)?;
    assert_eq!(out.completion, JsonParseCompletion::CompletedWithWarnings);
    assert_eq!(out.json_code, JsonCode::ZERO);
    assert_eq!(out.json_status, JsonStatus::TRUNCATED_VALUE);
    verify_populated_client(&target);
    Ok(())
}

/// Verifies `JSON PARSE` clean completion, syntax errors, conversion exceptions, and invalid option validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn json_parse_exceptions_and_validation() -> Result<()> {
    let mut simple = ParseTargetNode::elementary(fname("X")?, ValueCategory::Numeric, "0", None);
    let clean_res = json_parse(
        "{\u{0022}rx\u{0022}:7,\u{0022}ignored\u{0022}:1}",
        &mut simple,
        &JsonParseOptions::new().with_name_mapping(NameMapping::new(
            fname("X")?,
            NameOverride::try_rename("rx")?,
        )),
    )?;
    assert_eq!(clean_res.completion, JsonParseCompletion::Completed);
    assert_eq!(simple.elementary_value(), Some("7"));

    assert_eq!(
        json_parse("null", &mut simple, &JsonParseOptions::new())?.completion,
        JsonParseCompletion::Completed
    );

    let mut omit_t = ParseTargetNode::group(
        fname("ROOT")?,
        vec![
            ParseTargetNode::elementary(fname("K")?, ValueCategory::Alphanumeric, "", Some(5)),
            ParseTargetNode::table(
                fname("ARR")?,
                vec![ParseTargetNode::elementary(
                    fname("E")?,
                    ValueCategory::Numeric,
                    "0",
                    None,
                )],
            ),
            ParseTargetNode::group(
                fname("SUPP-SUB")?,
                vec![ParseTargetNode::elementary(
                    fname("Z")?,
                    ValueCategory::Alphanumeric,
                    "0",
                    None,
                )],
            ),
        ],
    );
    let omit_res = json_parse(
        "{\u{0022}K\u{0022}:\u{0022}ok\u{0022},\u{0022}ARR\u{0022}:[4],\u{0022}Z\u{0022}:\u{0022}skip\u{0022},\u{0022}UNSEEN\u{0022}:1}",
        &mut omit_t,
        &JsonParseOptions::new()
            .with_name_mapping(NameMapping::new(fname("ROOT")?, NameOverride::Omitted))
            .with_name_mapping(NameMapping::new(fname("SUPP-SUB")?, NameOverride::Omitted))
            .with_suppressed_field(fname("SUPP-SUB")?),
    )?;
    assert_eq!(omit_res.completion, JsonParseCompletion::Completed);

    let syn_out = json_parse("{bad", &mut simple, &JsonParseOptions::new())?;
    assert_eq!(syn_out.completion, JsonParseCompletion::Exception);
    assert_eq!(syn_out.json_code, JsonCode::SYNTAX_ERROR);
    assert!(syn_out.error_offset.is_some());

    assert_eq!(
        json_parse("[1,2]", &mut simple, &JsonParseOptions::new())?.completion,
        JsonParseCompletion::Exception
    );
    Ok(())
}

/// Verifies `JSON PARSE` type-conversion errors and invalid `OMITTED` target option rejection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn json_parse_conversion_errors_and_invalid_options() -> Result<()> {
    let mut simple = ParseTargetNode::elementary(fname("X")?, ValueCategory::Numeric, "0", None);

    let mut err_target = ParseTargetNode::group(
        fname("G")?,
        vec![
            ParseTargetNode::group(fname("SUB")?, vec![]),
            ParseTargetNode::table(fname("TBL")?, vec![]),
            ParseTargetNode::elementary(fname("BM")?, ValueCategory::Alphanumeric, "", None),
            ParseTargetNode::elementary(fname("N1")?, ValueCategory::Numeric, "0", None),
            ParseTargetNode::elementary(fname("N2")?, ValueCategory::Numeric, "0", None),
            ParseTargetNode::elementary(fname("N3")?, ValueCategory::Numeric, "0", None),
            ParseTargetNode::elementary(fname("S1")?, ValueCategory::Alphanumeric, "", None),
        ],
    );
    let err_opts = JsonParseOptions::new()
        .with_name_mapping(NameMapping::new(fname("G")?, NameOverride::Omitted))
        .with_boolean_mapping(JsonBooleanMapping::one_zero(fname("BM")?));
    let conv_out = json_parse(
        concat!(
            "{\u{0022}SUB\u{0022}:123,\u{0022}TBL\u{0022}:456,\u{0022}BM\u{0022}:\u{0022}notbool\u{0022},",
            "\u{0022}N1\u{0022}:\u{0022}abc\u{0022},\u{0022}N2\u{0022}:\u{0022}1e999999999999\u{0022},",
            "\u{0022}N3\u{0022}:true,\u{0022}S1\u{0022}:[1]}"
        ),
        &mut err_target,
        &err_opts,
    )?;
    assert_eq!(conv_out.completion, JsonParseCompletion::Exception);
    assert_eq!(conv_out.json_code, JsonCode::CONVERSION_ERROR);

    let bad_mantissa = json_parse(
        "\u{0022}badE2\u{0022}",
        &mut simple,
        &JsonParseOptions::new()
            .with_name_mapping(NameMapping::new(fname("X")?, NameOverride::Omitted)),
    )?;
    assert_eq!(bad_mantissa.completion, JsonParseCompletion::Exception);

    let mut invalid_target = ParseTargetNode::group(
        fname("G")?,
        vec![ParseTargetNode::elementary(
            fname("SC")?,
            ValueCategory::Alphanumeric,
            "",
            None,
        )],
    );
    let invalid_opts = JsonParseOptions::new()
        .with_name_mapping(NameMapping::new(fname("SC")?, NameOverride::Omitted));
    assert!(json_parse("{}", &mut invalid_target, &invalid_opts).is_err());

    // Also exercise table element validation loop in `validate_target_overrides`.
    let mut tbl_with_invalid = ParseTargetNode::table(fname("T")?, vec![invalid_target]);
    assert!(json_parse("[]", &mut tbl_with_invalid, &invalid_opts).is_err());
    Ok(())
}
