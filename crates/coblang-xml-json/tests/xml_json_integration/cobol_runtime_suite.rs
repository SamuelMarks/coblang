//! Integration tests for `cobol_runtime_suite` (cobol runtime suite).

use coblang_xml_json::cobol_runtime::{
    CobolGenCategory, CobolGenNode, CobolGenNodeKind, CobolGenericSuppress, CobolJsonGenOptions,
    CobolSuppressMask, CobolXmlDeclMode, CobolXmlGenOptions, CobolXmlPostAction,
    CobolXmlStreamEvent, CobolXmlStreamMode, CobolXmlStreamParser, DecimalSepMode, JustifiedTrim,
    SuppressPlacementFilter, XML_CODE_FATAL_SYNTAX, XML_CODE_UNDECLARED_ATTR_NS,
    XML_CODE_UNDECLARED_ELEM_NS, XML_GEN_CODE_HEX_ENCODED, XML_GEN_CODE_INVALID_NAMESPACE,
    XML_GEN_CODE_INVALID_PREFIX, cobol_json_generate_into_buffer, cobol_xml_generate_into_buffer,
};
use coblang_xml_json::{
    JsonCode, NameOverride, SuppressCategoryFilter, XmlAttributeMode, XmlCode, XmlNodePlacement,
};

/// Constructs an elementary [`CobolGenNode`].
///
/// # Arguments
///
/// * `field_id` - Numeric field identifier.
/// * `name` - Raw COBOL field name.
/// * `category` - [`CobolGenCategory`].
/// * `formatted` - Formatted canonical value.
/// * `raw` - Raw storage bytes.
fn elem_node(
    field_id: u32,
    name: &str,
    category: CobolGenCategory,
    formatted: &str,
    raw: &[u8],
) -> CobolGenNode {
    CobolGenNode {
        field_id,
        raw_name: String::from(name),
        kind: CobolGenNodeKind::Elementary {
            category,
            formatted: String::from(formatted),
            raw_bytes: raw.to_vec(),
        },
    }
}

/// Runs a complete single- or multi-segment [`CobolXmlStreamParser`] session, returning collected events.
///
/// # Arguments
///
/// * `mode` - `Xmlss` vs `Compat`.
/// * `segments` - Ordered input byte slices fed across `END-OF-INPUT` boundaries.
/// * `recover_ns` - Whether recoverable namespace exceptions reset `XML-CODE` to `0`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_stream(
    mode: CobolXmlStreamMode,
    segments: &[&[u8]],
    recover_ns: bool,
) -> (Vec<CobolXmlStreamEvent>, bool, bool) {
    let mut parser = CobolXmlStreamParser::new(String::from("prog.cob"), 42, mode);
    let mut seg_idx = if let Some(&first) = segments.first() {
        parser.feed_segment(first);
        1_usize
    } else {
        0_usize
    };
    let mut out = Vec::new();
    while let Some(ev) = parser.next_event() {
        let code_after = if ev.event_name == "END-OF-INPUT" {
            i32::from(seg_idx < segments.len())
        } else if ev.event_name == "EXCEPTION"
            && matches!(
                ev.xml_code,
                XML_CODE_UNDECLARED_ATTR_NS | XML_CODE_UNDECLARED_ELEM_NS
            )
        {
            if recover_ns { 0 } else { ev.xml_code }
        } else {
            ev.xml_code
        };
        out.push(ev);
        match parser.after_handler(code_after) {
            CobolXmlPostAction::Finished => break,
            CobolXmlPostAction::Continue => {}
            CobolXmlPostAction::NeedMoreInput => {
                if let Some(&seg) = segments.get(seg_idx) {
                    parser.feed_segment(seg);
                    seg_idx += 1;
                }
            }
        }
    }
    assert!(parser.next_event().is_none());
    (out, parser.had_exception(), parser.clear_event_on_exit())
}

/// Tests `CobolSuppressMask`, `SuppressPlacementFilter`, and `cobol_xml_generate_into_buffer` across
/// namespaces, declarations, attributes, content, hex encoding, suppression, and overflow.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn xml_generate_namespaces_attributes_suppression_hex_and_overflow() -> coblang_common::Result<()> {
    let alpha_std = CobolGenCategory::Alphanumeric(JustifiedTrim::Standard);

    assert_eq!(CobolSuppressMask::UNCONDITIONAL.bits(), 0);
    assert!(CobolSuppressMask::UNCONDITIONAL.matches_elementary(alpha_std, "x", b"x"));
    let m_zero = CobolSuppressMask::from_bits(CobolSuppressMask::ZERO);
    assert!(m_zero.matches_elementary(CobolGenCategory::Numeric, "0.00", b"000"));
    assert!(!m_zero.matches_elementary(CobolGenCategory::Numeric, "1.00", b"100"));
    assert!(m_zero.matches_elementary(alpha_std, "00", b"00"));
    assert!(!m_zero.matches_elementary(alpha_std, "", b""));
    assert!(!m_zero.matches_elementary(CobolGenCategory::NumericEdited, "0.0", b"0.0"));

    let m_space = CobolSuppressMask::from_bits(CobolSuppressMask::SPACE);
    assert!(m_space.matches_elementary(alpha_std, "  ", b"  "));
    assert!(!m_space.matches_elementary(alpha_std, "", b""));
    assert!(!m_space.matches_elementary(alpha_std, "a ", b"a "));

    let m_low = CobolSuppressMask::from_bits(CobolSuppressMask::LOW_VALUE);
    assert!(m_low.matches_elementary(alpha_std, "", &[0, 0]));
    assert!(!m_low.matches_elementary(alpha_std, "", &[]));
    assert!(!m_low.matches_elementary(alpha_std, "", &[0, 1]));

    let m_high = CobolSuppressMask::from_bits(CobolSuppressMask::HIGH_VALUE);
    assert!(m_high.matches_elementary(alpha_std, "", &[0xFF, 0xFF]));
    assert!(!m_high.matches_elementary(alpha_std, "", &[]));
    assert!(!m_high.matches_elementary(alpha_std, "", &[0xFF, 0xFE]));

    assert!(SuppressPlacementFilter::Any.matches(XmlNodePlacement::Element));
    assert!(SuppressPlacementFilter::ElementOnly.matches(XmlNodePlacement::Element));
    assert!(!SuppressPlacementFilter::ElementOnly.matches(XmlNodePlacement::Attribute));
    assert!(SuppressPlacementFilter::AttributeOnly.matches(XmlNodePlacement::Attribute));
    assert!(!SuppressPlacementFilter::AttributeOnly.matches(XmlNodePlacement::Content));
    assert!(SuppressPlacementFilter::ContentOnly.matches(XmlNodePlacement::Content));
    assert!(!SuppressPlacementFilter::ContentOnly.matches(XmlNodePlacement::Element));

    let simple_root = elem_node(1, "9bad!tag:x", alpha_std, "A&B<C>", b"A&B<C>  ");
    let mut dest = [0_u8; 256];

    let mut bad_ns_opts = CobolXmlGenOptions {
        namespace_raw: Some(vec![0xFF, 0xFE]),
        ..CobolXmlGenOptions::default()
    };
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &bad_ns_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE)
    );
    bad_ns_opts.namespace_raw = Some(b"http://bad/<uri>".to_vec());
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &bad_ns_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE)
    );
    bad_ns_opts.namespace_raw = Some(b"http://bad/>uri".to_vec());
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &bad_ns_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE)
    );
    bad_ns_opts.namespace_raw = Some("http://bad/\u{FFFE}".as_bytes().to_vec());
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &bad_ns_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE)
    );
    bad_ns_opts.namespace_raw = Some(br#"http://bad/"uri"#.to_vec());
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &bad_ns_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE)
    );
    bad_ns_opts.namespace_raw = Some(vec![b'h', 0x01, b'x']);
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &bad_ns_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE)
    );

    let mut pfx_opts = CobolXmlGenOptions {
        namespace_raw: Some(b"   ".to_vec()),
        namespace_prefix_raw: Some(b"ns".to_vec()),
        ..CobolXmlGenOptions::default()
    };
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &pfx_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_PREFIX)
    );
    pfx_opts.namespace_prefix_raw = Some(vec![0xFF]);
    assert_eq!(
        cobol_xml_generate_into_buffer(&simple_root, &pfx_opts, &mut dest).xml_code,
        XmlCode::new(XML_GEN_CODE_INVALID_PREFIX)
    );
    pfx_opts.namespace_raw = Some(b"http://ex.com&v=1".to_vec());
    for bad_p in [&b"xml"[..], &b"xmlns"[..], &b"1bad"[..]] {
        pfx_opts.namespace_prefix_raw = Some(bad_p.to_vec());
        assert_eq!(
            cobol_xml_generate_into_buffer(&simple_root, &pfx_opts, &mut dest).xml_code,
            XmlCode::new(XML_GEN_CODE_INVALID_PREFIX)
        );
    }
    pfx_opts.namespace_prefix_raw = Some(b"   ".to_vec());
    pfx_opts.xml_decl = CobolXmlDeclMode::IncludeLf;
    let res_default_ns = cobol_xml_generate_into_buffer(&simple_root, &pfx_opts, &mut dest);
    assert_eq!(res_default_ns.xml_code, XmlCode::ZERO);
    let rendered =
        std::str::from_utf8(dest.get(..res_default_ns.full_count).unwrap_or(&[])).unwrap_or("");
    assert!(rendered.contains(r#"xmlns="http://ex.com&amp;v=1""#));

    let mut tiny = [0_u8; 5];
    let ovf = cobol_xml_generate_into_buffer(&simple_root, &pfx_opts, &mut tiny);
    assert_eq!(ovf.xml_code, XmlCode::BUFFER_OVERFLOW);
    core::hint::black_box(Ok(()))
}

/// Builds a rich multi-level [`CobolGenNode`] fixture for `XML GENERATE` tests.
fn build_complex_xml_tree() -> CobolGenNode {
    let alpha_std = CobolGenCategory::Alphanumeric(JustifiedTrim::Standard);
    let alpha_right = CobolGenCategory::Alphanumeric(JustifiedTrim::Right);
    let attr_special = [b'a', b'&', b'<', b'>', 0x22, 0x09, 0x0A, 0x0D, b'b', b' '];
    CobolGenNode {
        field_id: 10,
        raw_name: String::from("ROOT"),
        kind: CobolGenNodeKind::Group {
            children: vec![
                elem_node(11, "attr1", alpha_std, "", &attr_special),
                elem_node(12, "FILLER", alpha_std, "", b"ignored"),
                elem_node(13, "sup_attr", alpha_std, "", b"   "),
                elem_node(14, "bad_attr", alpha_std, "", &[0xFE]),
                elem_node(15, "cnt_ok", CobolGenCategory::Numeric, "12.34", b"1234"),
                elem_node(16, "cnt_sup", CobolGenCategory::Numeric, "0.00", b"000"),
                elem_node(17, "cnt_bad", alpha_std, "", &[0xFE]),
                elem_node(18, "empty:el", alpha_std, "", b""),
                elem_node(19, "sp_el", alpha_std, "   ", b"   "),
                elem_node(20, "rj_el", alpha_right, "  hi", b"  hi"),
                elem_node(
                    21,
                    "ed_el",
                    CobolGenCategory::NumericEdited,
                    "$1.00",
                    b"$1.00",
                ),
                elem_node(22, "raw_bin", alpha_std, "", &[0xFF, 0xFE]),
                elem_node(23, "ctrl_ch", alpha_std, "", &[0x02]),
                elem_node(24, "", alpha_std, "x", b"x"),
                elem_node(25, "uncond_leaf", alpha_std, "x", b"x"),
                elem_node(26, "cond_leaf", alpha_std, "   ", b"   "),
                CobolGenNode {
                    field_id: 27,
                    raw_name: String::from("TBL"),
                    kind: CobolGenNodeKind::Table {
                        occurrences: vec![
                            elem_node(28, "ITEM", CobolGenCategory::Boolean, "true", b"1"),
                            elem_node(29, "FILLER", alpha_std, "skip", b"skip"),
                        ],
                    },
                },
                CobolGenNode {
                    field_id: 30,
                    raw_name: String::from("FILLER"),
                    kind: CobolGenNodeKind::Group {
                        children: vec![elem_node(31, "FLAT", alpha_std, "ok", b"ok")],
                    },
                },
                CobolGenNode {
                    field_id: 32,
                    raw_name: String::from("FILLER"),
                    kind: CobolGenNodeKind::Group {
                        children: vec![elem_node(33, "FILLER", alpha_std, "no", b"no")],
                    },
                },
                CobolGenNode {
                    field_id: 34,
                    raw_name: String::from("EMPTYG"),
                    kind: CobolGenNodeKind::Group {
                        children: vec![elem_node(35, "a", alpha_std, "1", b"1")],
                    },
                },
                CobolGenNode {
                    field_id: 36,
                    raw_name: String::from("SUPG"),
                    kind: CobolGenNodeKind::Group {
                        children: vec![elem_node(37, "FILLER", alpha_std, "x", b"x")],
                    },
                },
            ],
        },
    }
}

/// Tests `cobol_xml_generate_into_buffer` complex group/table/attribute/content/hex/suppression tree.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn xml_generate_complex_hierarchy_hex_and_omitted_roots() -> coblang_common::Result<()> {
    let tree = build_complex_xml_tree();

    let mut opts = CobolXmlGenOptions {
        xml_decl: CobolXmlDeclMode::Omit,
        attr_mode: XmlAttributeMode::WithAttributes,
        decimal_sep: DecimalSepMode::Comma,
        namespace_raw: Some(b"http://ns.example/v1  ".to_vec()),
        namespace_prefix_raw: Some(b"ns  ".to_vec()),
        ..CobolXmlGenOptions::default()
    };
    opts.name_overrides
        .insert(10, NameOverride::Rename(String::from("DOC")));
    opts.name_overrides
        .insert(21, NameOverride::Rename(String::new()));
    opts.name_overrides.insert(37, NameOverride::Omitted);
    for id in [15, 16, 17] {
        opts.type_overrides.insert(id, XmlNodePlacement::Content);
    }
    for id in [18, 19, 20, 21, 22, 23, 25, 26, 28, 31] {
        opts.type_overrides.insert(id, XmlNodePlacement::Element);
    }
    for (id, mask) in [
        (13, CobolSuppressMask::from_bits(CobolSuppressMask::SPACE)),
        (25, CobolSuppressMask::UNCONDITIONAL),
        (26, CobolSuppressMask::from_bits(CobolSuppressMask::SPACE)),
    ] {
        opts.field_suppress.insert(id, mask);
    }
    for (cat, plc, bits) in [
        (
            SuppressCategoryFilter::NumericOnly,
            SuppressPlacementFilter::ContentOnly,
            CobolSuppressMask::ZERO,
        ),
        (
            SuppressCategoryFilter::NonNumericOnly,
            SuppressPlacementFilter::Any,
            CobolSuppressMask::HIGH_VALUE,
        ),
        (
            SuppressCategoryFilter::Any,
            SuppressPlacementFilter::ElementOnly,
            CobolSuppressMask::LOW_VALUE,
        ),
    ] {
        opts.generic_suppress.push(CobolGenericSuppress {
            category: cat,
            placement: plc,
            mask: CobolSuppressMask::from_bits(bits),
        });
    }
    let mut big = [0_u8; 1024];
    let res = cobol_xml_generate_into_buffer(&tree, &opts, &mut big);
    assert_eq!(res.xml_code, XmlCode::new(XML_GEN_CODE_HEX_ENCODED));
    let xml = std::str::from_utf8(big.get(..res.full_count).unwrap_or(&[])).unwrap_or("");
    assert!(xml.contains(r#"<ns:DOC xmlns:ns="http://ns.example/v1""#));
    assert!(xml.contains("12,34"));
    assert!(
        xml.to_ascii_lowercase()
            .contains("<hex.ns:raw_bin>fffe</hex.ns:raw_bin>")
    );
    assert!(xml.contains(r#"<ns:EMPTYG a="1"/>"#));
    core::hint::black_box(Ok(()))
}

/// Tests `cobol_xml_generate_into_buffer` omitted/filler/suppressed root nodes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn xml_generate_omitted_filler_and_suppressed_roots() -> coblang_common::Result<()> {
    let alpha_std = CobolGenCategory::Alphanumeric(JustifiedTrim::Standard);
    let mut big = [0_u8; 128];

    let omitted_root = CobolGenNode {
        field_id: 90,
        raw_name: String::from("FILLER"),
        kind: CobolGenNodeKind::Group {
            children: vec![elem_node(91, "N", CobolGenCategory::Numeric, "7.5", b"75")],
        },
    };
    let def_opts = CobolXmlGenOptions::default();
    let r2 = cobol_xml_generate_into_buffer(&omitted_root, &def_opts, &mut big);
    assert_eq!(big.get(..r2.full_count), Some(&b"<N>7.5</N>"[..]));

    let filler_leaf = elem_node(92, "FILLER", alpha_std, "x", b"x");
    let r3 = cobol_xml_generate_into_buffer(&filler_leaf, &def_opts, &mut big);
    assert_eq!(r3.full_count, 0);

    let suppressed_leaf = elem_node(93, "S", alpha_std, " ", b" ");
    let mut sup_opts = CobolXmlGenOptions::default();
    sup_opts
        .field_suppress
        .insert(93, CobolSuppressMask::from_bits(CobolSuppressMask::SPACE));
    assert_eq!(
        cobol_xml_generate_into_buffer(&suppressed_leaf, &sup_opts, &mut big).full_count,
        0
    );
    core::hint::black_box(Ok(()))
}

/// Tests `cobol_json_generate_into_buffer` across all categories, suppression, OMITTED root/child, and overflow.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn json_generate_categories_suppression_omitted_and_overflow() -> coblang_common::Result<()> {
    let alpha = CobolGenCategory::Alphanumeric(JustifiedTrim::Standard);
    let tree = CobolGenNode {
        field_id: 1,
        raw_name: String::from("WRAP"),
        kind: CobolGenNodeKind::Group {
            children: vec![
                elem_node(2, "str", alpha, "hi ", b"hi "),
                elem_node(3, "num", CobolGenCategory::Numeric, "3.14", b"314"),
                elem_node(4, "ed", CobolGenCategory::NumericEdited, "$5.00", b"$5.00"),
                elem_node(5, "bt", CobolGenCategory::Boolean, "true", b"1"),
                elem_node(6, "bf", CobolGenCategory::Boolean, "false", b"0"),
                elem_node(7, "sup_uncond", alpha, "x", b"x"),
                elem_node(8, "sup_cond", alpha, " ", b" "),
                CobolGenNode {
                    field_id: 9,
                    raw_name: String::from("ARR"),
                    kind: CobolGenNodeKind::Table {
                        occurrences: vec![
                            elem_node(10, "E", CobolGenCategory::Numeric, "1", b"1"),
                            elem_node(11, "E", alpha, " ", b" "),
                            elem_node(19, "E", alpha, "x", b"x"),
                        ],
                    },
                },
                CobolGenNode {
                    field_id: 12,
                    raw_name: String::from("EMPTY_ARR"),
                    kind: CobolGenNodeKind::Table {
                        occurrences: vec![elem_node(13, "E", alpha, " ", b" ")],
                    },
                },
                CobolGenNode {
                    field_id: 14,
                    raw_name: String::from("EMPTY_GRP"),
                    kind: CobolGenNodeKind::Group {
                        children: vec![elem_node(15, "E", alpha, " ", b" ")],
                    },
                },
                CobolGenNode {
                    field_id: 16,
                    raw_name: String::from("FILLER"),
                    kind: CobolGenNodeKind::Group {
                        children: vec![elem_node(17, "flat", alpha, "v", b"v")],
                    },
                },
                elem_node(18, "FILLER", alpha, "ignored", b"ignored"),
            ],
        },
    };

    let mut opts = CobolJsonGenOptions {
        decimal_sep: DecimalSepMode::Comma,
        ..CobolJsonGenOptions::default()
    };
    opts.name_overrides
        .insert(2, NameOverride::Rename(String::from("greeting")));
    opts.field_suppress
        .insert(7, CobolSuppressMask::UNCONDITIONAL);
    opts.field_suppress
        .insert(19, CobolSuppressMask::UNCONDITIONAL);
    opts.generic_suppress.push(CobolGenericSuppress {
        category: SuppressCategoryFilter::NonNumericOnly,
        placement: SuppressPlacementFilter::Any,
        mask: CobolSuppressMask::from_bits(CobolSuppressMask::SPACE),
    });

    let mut buf = [0_u8; 512];
    let res = cobol_json_generate_into_buffer(&tree, &opts, &mut buf);
    assert_eq!(res.json_code, JsonCode::ZERO);
    let json = std::str::from_utf8(buf.get(..res.full_count).unwrap_or(&[])).unwrap_or("");
    assert!(json.contains(r#""greeting":"hi""#));
    assert!(json.contains(r#""num":3,14"#));
    assert!(json.contains(r#""ed":"$5.00""#));
    assert!(json.contains(r#""bt":true,"bf":false"#));
    assert!(json.contains(r#""ARR":[1]"#));
    assert!(json.contains(r#""flat":"v""#));

    let mut p_opts = CobolJsonGenOptions::default();
    p_opts.name_overrides.insert(1, NameOverride::Omitted);
    let r_omit = cobol_json_generate_into_buffer(&tree, &p_opts, &mut buf);
    assert_eq!(r_omit.json_code, JsonCode::ZERO);

    let mut small = [0_u8; 4];
    let r_ovf = cobol_json_generate_into_buffer(&tree, &p_opts, &mut small);
    assert_eq!(r_ovf.json_code, JsonCode::new(1));
    core::hint::black_box(Ok(()))
}

/// Tests `cobol_json_generate_into_buffer` root table, empty named group, and elementary root.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn json_generate_root_table_empty_group_and_scalar() -> coblang_common::Result<()> {
    let mut buf = [0_u8; 64];

    let root_tbl = CobolGenNode {
        field_id: 50,
        raw_name: String::new(),
        kind: CobolGenNodeKind::Table {
            occurrences: Vec::new(),
        },
    };
    let r_tbl =
        cobol_json_generate_into_buffer(&root_tbl, &CobolJsonGenOptions::default(), &mut buf);
    assert_eq!(buf.get(..r_tbl.full_count), Some(&b"[]"[..]));

    let empty_named = CobolGenNode {
        field_id: 60,
        raw_name: String::from("R"),
        kind: CobolGenNodeKind::Group {
            children: Vec::new(),
        },
    };
    let r_en =
        cobol_json_generate_into_buffer(&empty_named, &CobolJsonGenOptions::default(), &mut buf);
    assert_eq!(buf.get(..r_en.full_count), Some(&br#"{"R":{}}"#[..]));

    let root_leaf = elem_node(61, "S", CobolGenCategory::Numeric, "42", b"42");
    let r_lf =
        cobol_json_generate_into_buffer(&root_leaf, &CobolJsonGenOptions::default(), &mut buf);
    assert_eq!(buf.get(..r_lf.full_count), Some(&br#"{"S":42}"#[..]));
    core::hint::black_box(Ok(()))
}

/// Tests [`CobolXmlStreamParser`] across `Xmlss` and `Compat` modes, segmented `END-OF-INPUT`,
/// declarations, comments, CDATA, PIs, DOCTYPE, namespaces, entities, 300-byte splits, and errors.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn xml_stream_parser_segmented_constructs_namespaces_entities_and_errors()
-> coblang_common::Result<()> {
    let mut seg4 = Vec::new();
    seg4.extend_from_slice(
        br#" comment--><?pi-tgt pi data?><ns:root xmlns="http://def" xmlns:ns='http://ns' a="1"#,
    );
    seg4.extend_from_slice(&[0x09, 0x0D, 0x0A]);
    seg4.extend_from_slice(br#"2" ns:b='&lt;&gt;&amp;&apos;&quot;&#65;&#x42;&#X43;'>"#);

    let mut seg5 = vec![b'x'; 305];
    seg5.extend_from_slice(&[0x0D, 0x0A, 0x0D]);
    seg5.extend_from_slice(b"&am");

    let seg1 = b"<?xm";
    let seg2 = br#"l version='1.0' encoding="UTF-8" standalone='yes' extra='1'?> <!DOC"#;
    let seg3 = b"TYPE root> <!--a";
    let seg6 = b"p;<![CDA";
    let seg7_ok = br#"TA[raw<cdata>]]><child xmlns=""/></ns:root>"#;

    let (evs, had_exc, clr) = run_stream(
        CobolXmlStreamMode::Xmlss,
        &[seg1, seg2, seg3, &seg4, &seg5, seg6, seg7_ok],
        true,
    );
    assert!(!had_exc && !clr);
    assert!(
        evs.iter()
            .any(|e| e.event_name == "VERSION-INFORMATION" && e.xml_text == "1.0")
    );
    assert!(
        evs.iter()
            .any(|e| e.event_name == "ENCODING-DECLARATION" && e.xml_text == "UTF-8")
    );
    assert!(
        evs.iter()
            .any(|e| e.event_name == "STANDALONE-DECLARATION" && e.xml_text == "yes")
    );
    assert!(
        evs.iter()
            .any(|e| e.event_name == "DOCUMENT-TYPE-DECLARATION")
    );
    assert!(
        evs.iter()
            .any(|e| e.event_name == "COMMENT" && e.xml_text == "a comment")
    );
    assert!(
        evs.iter()
            .any(|e| e.event_name == "PROCESSING-INSTRUCTION-TARGET" && e.xml_text == "pi-tgt")
    );
    assert!(evs.iter().any(|e| e.event_name == "NAMESPACE-DECLARATION"));
    assert!(
        evs.iter()
            .any(|e| e.event_name == "CONTENT-CHARACTERS" && e.xml_information == 2)
    );
    assert!(evs.iter().any(|e| e.event_name == "START-OF-CDATA-SECTION"));
    assert!(evs.iter().any(|e| e.event_name == "END-OF-DOCUMENT"));

    let (evs_sc, exc_sc, _) = run_stream(
        CobolXmlStreamMode::Compat,
        &[br#"  <solo xmlns:p="http://p" p:k="v&amp;1"/>  "#],
        true,
    );
    assert!(!exc_sc);
    assert!(
        !evs_sc
            .iter()
            .any(|e| e.event_name == "NAMESPACE-DECLARATION")
    );
    assert!(evs_sc.iter().any(|e| e.event_name == "END-OF-DOCUMENT"));

    let (evs_rec, exc_rec, _) =
        run_stream(CobolXmlStreamMode::Xmlss, &[br#"<u:r u2:a="1"/>"#], true);
    assert!(!exc_rec);
    assert!(
        evs_rec
            .iter()
            .any(|e| e.xml_code == XML_CODE_UNDECLARED_ATTR_NS)
    );
    assert!(
        evs_rec
            .iter()
            .any(|e| e.xml_code == XML_CODE_UNDECLARED_ELEM_NS)
    );

    let (_, exc_norec, _) = run_stream(CobolXmlStreamMode::Xmlss, &[b"<u:r/>"], false);
    assert!(exc_norec);
    assert_stream_handler_exit_and_empty_input();
    core::hint::black_box(Ok(()))
}

/// Verifies negative/non-zero `after_handler` exit transitions and empty-document syntax error reporting.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn assert_stream_handler_exit_and_empty_input() {
    let mut p_minus1 =
        CobolXmlStreamParser::new(String::from("p.cob"), 1, CobolXmlStreamMode::Xmlss);
    p_minus1.feed_segment(b"<a/>");
    let _ignored = p_minus1.next_event();
    assert_eq!(p_minus1.after_handler(-1), CobolXmlPostAction::Finished);
    assert!(p_minus1.had_exception() && p_minus1.clear_event_on_exit());

    let mut p_nz = CobolXmlStreamParser::new(String::from("p.cob"), 1, CobolXmlStreamMode::Xmlss);
    p_nz.feed_segment(b"<a/>");
    let _ignored = p_nz.next_event();
    assert_eq!(p_nz.after_handler(99), CobolXmlPostAction::Finished);
    assert!(p_nz.had_exception() && !p_nz.clear_event_on_exit());

    let mut p_eoi_nz =
        CobolXmlStreamParser::new(String::from("p.cob"), 1, CobolXmlStreamMode::Xmlss);
    p_eoi_nz.feed_segment(b"<a");
    let _ignored = p_eoi_nz.next_event();
    assert_eq!(p_eoi_nz.after_handler(0), CobolXmlPostAction::Continue);
    let _ignored = p_eoi_nz.next_event();
    assert_eq!(p_eoi_nz.after_handler(5), CobolXmlPostAction::Finished);
    assert!(p_eoi_nz.had_exception());

    let (evs_empty, exc_empty, _) = run_stream(CobolXmlStreamMode::Xmlss, &[b""], false);
    assert!(exc_empty);
    assert!(
        evs_empty
            .iter()
            .any(|e| e.xml_code == XML_CODE_FATAL_SYNTAX)
    );
}

/// Tests [`CobolXmlStreamParser`] fatal syntax diagnostics and 305-byte split boundaries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn xml_stream_parser_malformed_inputs_and_split_boundaries() -> coblang_common::Result<()> {
    let bad_inputs: &[&[u8]] = &[
        b"<?xml ",
        b"<?xml bad?>",
        br#"<?xml ="1"?>"#,
        b"<?xml a=1?>",
        br#"<?xml a="1?>"#,
        b"plain_outside_root",
        b"</>",
        b"<unclosed",
        b"<!--unclosed",
        b"<![CDATA[unclosed",
        b"<![CDATA[outside]]>",
        b"<?unclosed",
        b"<??>",
        br#"<a><?xml version="1.0"?></a>"#,
        b"<!DOCTYPE unclosed",
        b"</a>",
        b"<a></b>",
        b"<1bad/>",
        b"<1bad:ok/>",
        b"<a:1bad/>",
        br#"<p:a xmlns:p="http://p" xmlns:q="http://q"></q:a>"#,
        b"<a bad/>",
        br#"<a k="&bad;"/>"#,
        b"<a>&unclosed",
        b"<a>&unclosed</a>",
        b"<a>&unknown;</a>",
        b"<a>&#x0;</a>",
        b"<a>&#0;</a>",
        b"<a>&#xZZ;</a>",
        b"<a>&#xyz;</a>",
        b"<a>&#;</a>",
        b"<a>&#99999999;</a>",
        b"<a>",
        b"<a>dangling",
    ];
    for &bad in bad_inputs {
        for mode in [CobolXmlStreamMode::Compat, CobolXmlStreamMode::Xmlss] {
            let (b_evs, b_exc, _) = run_stream(mode, &[bad], false);
            assert!(b_exc);
            assert!(b_evs.iter().any(|e| e.xml_code == XML_CODE_FATAL_SYNTAX));
        }
    }

    // `<?xmlbeans` PI at start (not an XML declaration), nested element close, closed `&amp;` + plain
    // text at segment boundaries, 305-byte exact split before `</a>` (`TEXT_SPLIT` flush), and
    // 305-byte text truncated at EOF.
    let split_305 = vec![b'z'; 305];
    let mut unclosed_305 = b"<a>".to_vec();
    unclosed_305.extend_from_slice(&split_305);
    let (_, exc_305, _) = run_stream(CobolXmlStreamMode::Compat, &[&unclosed_305], false);
    assert!(exc_305);

    let (evs_more, exc_more, _) = run_stream(
        CobolXmlStreamMode::Xmlss,
        &[
            b"<?xmlbeans data?><a><b>plain",
            b" &amp; ok",
            b"</b>",
            &split_305,
            b"</a>",
        ],
        true,
    );
    assert!(!exc_more);
    assert!(
        evs_more
            .iter()
            .any(|e| e.event_name == "PROCESSING-INSTRUCTION-TARGET" && e.xml_text == "xmlbeans")
    );
    assert!(evs_more.iter().any(|e| e.event_name == "END-OF-DOCUMENT"));

    let (evs_split_close, exc_sc2, _) =
        run_stream(CobolXmlStreamMode::Xmlss, &[b"<?xml?><a>hi</", b"a>"], true);
    assert!(!exc_sc2);
    assert!(
        evs_split_close
            .iter()
            .any(|e| e.event_name == "END-OF-DOCUMENT")
    );

    let (evs_dt_quotes, exc_dt_quotes, _) = run_stream(
        CobolXmlStreamMode::Xmlss,
        &[b"<!DOCTYPE a PUBLIC 'pub>id' \"sys>id.dtd\"><a>ok</a>"],
        false,
    );
    assert!(!exc_dt_quotes);
    assert!(
        evs_dt_quotes
            .iter()
            .any(|e| e.event_name == "END-OF-DOCUMENT")
    );
    core::hint::black_box(Ok(()))
}
