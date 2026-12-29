//! Integration tests for `xml_validate_suite` (xml validate suite).

use coblang_common::{CoblangError, CodepageId, Result};
use coblang_diag::codepage::{UnmappedCodepagePolicy, encode_utf8_to_codepage};
use coblang_fileio::{VirtualFsBackend as _, global_memory_vfs};
use coblang_rt::set_force_memory_vfs_mode;
use coblang_rt::xml_json_oo_abi::{
    coblang_rt_m20_xml_parse_after, coblang_rt_m20_xml_parse_end, coblang_rt_m20_xml_parse_next,
    test_support::{
        read_xml_code, reset_m20_state, xml_parse_begin_slice, xml_parse_feed_slice,
        xml_parse_validated_slice,
    },
};
use coblang_xml_json::cobol_runtime::{CobolXmlStreamMode, CobolXmlStreamParser};
use coblang_xml_json::{
    CompiledXmlSchema, XMLSS_ERR_CARDINALITY_VIOLATION, XMLSS_ERR_DATATYPE_FACET,
    XMLSS_ERR_MISSING_REQUIRED_ATTR, XMLSS_ERR_PROHIBITED_ATTR, XMLSS_ERR_UNEXPECTED_ELEMENT,
    XmlEventKind, XmlParseCompletion, XmlParseOptions, XmlPrimitiveType, XmlSchemaKind,
    xml_parse_validating,
};

/// Verifies XSD compilation errors, primitive type parsing, and all `xs:restriction` facets.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xsd_compile_errors_and_simple_type_facets() -> Result<()> {
    assert!(CompiledXmlSchema::compile("   ", "empty.xsd").is_err());
    assert!(CompiledXmlSchema::compile("<xs:schema><unclosed>", "bad.xsd").is_err());
    assert!(CompiledXmlSchema::compile("<notSchema/>", "noroot.xsd").is_err());
    assert_eq!(XmlPrimitiveType::from_xsd_token("tns:CustomType"), None);
    assert_eq!(
        XmlPrimitiveType::from_xsd_token("xs:NCName"),
        Some(XmlPrimitiveType::String)
    );

    let xsd = r#"
        <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
          <xs:simpleType name="SkuCode">
            <xs:restriction base="xs:string">
              <xs:minLength value="3"/>
              <xs:maxLength value="6"/>
              <xs:enumeration value="ABC"/>
              <xs:enumeration value="XYZ123"/>
            </xs:restriction>
          </xs:simpleType>
          <xs:simpleType name="QtyType">
            <xs:restriction base="xs:integer">
              <xs:minInclusive value="1"/>
              <xs:maxInclusive value="100"/>
            </xs:restriction>
          </xs:simpleType>
          <xs:element name="line">
            <xs:complexType>
              <xs:sequence>
                <xs:element name="sku" type="tns:SkuCode"/>
                <xs:element name="qty" type="QtyType"/>
                <xs:element name="price" type="xs:decimal"/>
                <xs:element name="active" type="xs:boolean"/>
                <xs:element name="shipDate" type="xs:date"/>
                <xs:element name="note">
                  <xs:simpleType>
                    <xs:restriction base="xs:string">
                      <xs:maxLength value="4"/>
                    </xs:restriction>
                  </xs:simpleType>
                </xs:element>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
        </xs:schema>
    "#;
    let schema = CompiledXmlSchema::compile(xsd, "line.xsd")?;
    assert_eq!(schema.kind, XmlSchemaKind::W3cXsd);

    let valid_xml = "<line><sku>ABC</sku><qty>42</qty><price>+19.95</price><active>true</active><shipDate>2026-12-14</shipDate><note>ok</note></line>";
    let ok_out = xml_parse_validating(valid_xml, &XmlParseOptions::new(), schema.clone(), |_| {
        Ok(())
    })?;
    assert_eq!(ok_out.completion, XmlParseCompletion::Completed);

    let bad_cases = [
        "<line><sku>AB</sku><qty>1</qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>TOO_LONG</sku><qty>1</qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>NOPE</sku><qty>1</qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>0</qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>101</qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>nan</qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty></qty><price>1</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>+</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>.</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>1.2.3</price><active>1</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>-5.0</price><active>yes</active><shipDate>2026-01-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>5</price><active>0</active><shipDate>2026-13-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>5</price><active>0</active><shipDate>2026-12-32</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>5</price><active>0</active><shipDate>26-12-01</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>5</price><active>0</active><shipDate>2026-12</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>5</price><active>0</active><shipDate>abcd-ef-gh</shipDate><note>a</note></line>",
        "<line><sku>ABC</sku><qty>5</qty><price>5</price><active>false</active><shipDate>2026-05-20</shipDate><note>12345</note></line>",
    ];
    for sample in bad_cases {
        let out =
            xml_parse_validating(sample, &XmlParseOptions::new(), schema.clone(), |_| Ok(()))?;
        assert_eq!(
            out.completion,
            XmlParseCompletion::Exception,
            "sample: {sample}"
        );
        assert_eq!(
            out.registers.xml_code, XMLSS_ERR_DATATYPE_FACET,
            "sample: {sample}"
        );
    }
    Ok(())
}

/// Compiles the shared multi-compositor XSD test schema (`BagType`, `pick`, `seq`).
///
/// # Errors
///
/// Propagates schema compilation errors.
fn compile_multi_compositor_test_xsd() -> Result<CompiledXmlSchema> {
    let xsd = r#"
        <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
          <xs:simpleType name="Code3">
            <xs:restriction base="xs:string">
              <xs:minLength value="2"/>
            </xs:restriction>
          </xs:simpleType>
          <xs:complexType name="BagType">
            <xs:all>
              <xs:element name="x" type="xs:integer"/>
              <xs:element name="y" type="xs:integer" minOccurs="0"/>
            </xs:all>
            <xs:attribute name="req" type="Code3" use="required"/>
            <xs:attribute name="opt" type="xs:integer"/>
            <xs:attribute name="forbid" use="prohibited"/>
            <xs:attribute name="inlineAttr">
              <xs:simpleType>
                <xs:restriction base="xs:integer">
                  <xs:minInclusive value="10"/>
                </xs:restriction>
              </xs:simpleType>
            </xs:attribute>
          </xs:complexType>
          <xs:element name="bag" type="tns:BagType"/>
          <xs:element name="pick">
            <xs:complexType>
              <xs:choice>
                <xs:element name="left" type="xs:string" maxOccurs="2"/>
                <xs:element name="right" type="xs:string"/>
              </xs:choice>
            </xs:complexType>
          </xs:element>
          <xs:element name="seq">
            <xs:complexType>
              <xs:sequence>
                <xs:element name="a" type="xs:string"/>
                <xs:element name="b" type="xs:string" minOccurs="0" maxOccurs="unbounded"/>
                <xs:element name="c" type="xs:string" maxOccurs="1"/>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
        </xs:schema>
    "#;
    CompiledXmlSchema::compile(xsd, "multi.xsd")
}

/// Verifies `xs:all`, `EmptyLeaf`, named `complexType`, and attribute `use` / facet validation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xsd_all_compositor_and_attributes() -> Result<()> {
    let schema = compile_multi_compositor_test_xsd()?;
    assert_eq!(schema.expected_root, None);

    // Valid `xs:all` (unordered y then x) + valid attributes.
    let ok_bag = xml_parse_validating(
        r#"<bag req="OK" opt="7" inlineAttr="12"><y>1</y><x>2</x></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(ok_bag.completion, XmlParseCompletion::Completed);

    // Missing required attribute, prohibited attribute, undeclared attribute, bad attribute facet.
    let miss_attr = xml_parse_validating(
        "<bag><x>1</x></bag>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(
        miss_attr.registers.xml_code,
        XMLSS_ERR_MISSING_REQUIRED_ATTR
    );

    let forbid_attr = xml_parse_validating(
        r#"<bag req="OK" forbid="1"><x>1</x></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(forbid_attr.registers.xml_code, XMLSS_ERR_PROHIBITED_ATTR);

    let undecl_attr = xml_parse_validating(
        r#"<bag req="OK" extra="1"><x>1</x></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(undecl_attr.registers.xml_code, XMLSS_ERR_PROHIBITED_ATTR);

    let bad_attr_val = xml_parse_validating(
        r#"<bag req="OK" inlineAttr="3"><x>1</x></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(bad_attr_val.registers.xml_code, XMLSS_ERR_DATATYPE_FACET);

    // `xs:all`: duplicate `<x>`, missing `<x>`, undeclared `<z>`, child inside leaf `<x><sub/></x>`.
    let dup_all = xml_parse_validating(
        r#"<bag req="OK"><x>1</x><x>2</x></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(dup_all.registers.xml_code, XMLSS_ERR_CARDINALITY_VIOLATION);

    let miss_all = xml_parse_validating(
        r#"<bag req="OK"><y>1</y></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(miss_all.registers.xml_code, XMLSS_ERR_CARDINALITY_VIOLATION);

    let undecl_all = xml_parse_validating(
        r#"<bag req="OK"><z/></bag>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(undecl_all.registers.xml_code, XMLSS_ERR_UNEXPECTED_ELEMENT);

    let leaf_child = xml_parse_validating(
        r#"<bag req="OK"><x><nested/></x></bag>"#,
        &XmlParseOptions::new(),
        schema,
        |_| Ok(()),
    )?;
    assert_eq!(leaf_child.registers.xml_code, XMLSS_ERR_UNEXPECTED_ELEMENT);
    Ok(())
}

/// Verifies `xs:choice` cardinality, exclusivity, and undeclared-child diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xsd_choice_validation() -> Result<()> {
    let schema = compile_multi_compositor_test_xsd()?;

    // `xs:choice`: valid repeated `<left>`, mixed `<left><right>`, empty `<pick/>`, exceeded `<left>` x3, undeclared.
    let ok_pick = xml_parse_validating(
        "<pick><left>1</left><left>2</left></pick>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(ok_pick.completion, XmlParseCompletion::Completed);

    let mix_pick = xml_parse_validating(
        "<pick><left>1</left><right>2</right></pick>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(mix_pick.registers.xml_code, XMLSS_ERR_CARDINALITY_VIOLATION);

    let empty_pick =
        xml_parse_validating("<pick/>", &XmlParseOptions::new(), schema.clone(), |_| {
            Ok(())
        })?;
    assert_eq!(
        empty_pick.registers.xml_code,
        XMLSS_ERR_CARDINALITY_VIOLATION
    );

    let over_pick = xml_parse_validating(
        "<pick><left>1</left><left>2</left><left>3</left></pick>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(
        over_pick.registers.xml_code,
        XMLSS_ERR_CARDINALITY_VIOLATION
    );

    let bad_pick = xml_parse_validating(
        "<pick><other/></pick>",
        &XmlParseOptions::new(),
        schema,
        |_| Ok(()),
    )?;
    assert_eq!(bad_pick.registers.xml_code, XMLSS_ERR_UNEXPECTED_ELEMENT);
    Ok(())
}

/// Verifies `xs:sequence`, user termination, syntax-error passthrough, and callback errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xsd_sequence_and_callbacks() -> Result<()> {
    let schema = compile_multi_compositor_test_xsd()?;

    // `xs:sequence`: skipped optional `<b>`, skipped required `<a>`, extra `<c>`, missing `<c>`, undeclared root.
    let ok_seq = xml_parse_validating(
        "<seq><a>1</a><c>2</c></seq>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(ok_seq.completion, XmlParseCompletion::Completed);

    let skip_req = xml_parse_validating(
        "<seq><c>2</c></seq>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(skip_req.registers.xml_code, XMLSS_ERR_CARDINALITY_VIOLATION);

    let extra_c = xml_parse_validating(
        "<seq><a>1</a><c>2</c><c>3</c></seq>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(extra_c.registers.xml_code, XMLSS_ERR_CARDINALITY_VIOLATION);

    let miss_c = xml_parse_validating(
        "<seq><a>1</a></seq>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(miss_c.registers.xml_code, XMLSS_ERR_CARDINALITY_VIOLATION);

    let unknown_root = xml_parse_validating(
        "<unknown/>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(
        unknown_root.registers.xml_code,
        XMLSS_ERR_UNEXPECTED_ELEMENT
    );

    // User termination (`XML-CODE = -1`), syntax error pass-through, and callback `Err`.
    let term_out = xml_parse_validating(
        "<seq><a>1</a><c>2</c></seq>",
        &XmlParseOptions::new(),
        schema.clone(),
        |reg| {
            if reg.xml_event == XmlEventKind::StartOfElement {
                reg.request_terminate();
            }
            Ok(())
        },
    )?;
    assert_eq!(term_out.completion, XmlParseCompletion::TerminatedByUser);

    let syn_err = xml_parse_validating(
        "<seq><a></seq>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(syn_err.completion, XmlParseCompletion::Exception);

    let cb_err = xml_parse_validating(
        "<seq><a>1</a><c>2</c></seq>",
        &XmlParseOptions::new(),
        schema,
        |_| {
            Err(CoblangError::XmlSchemaValidation {
                schema_label: String::from("cb"),
                line: coblang_common::LineNumber::ONE,
                reason: String::from("abort"),
            })
        },
    );
    assert!(cb_err.is_err());
    Ok(())
}

/// Verifies XML 1.0 `DTD` compilation (`<!DOCTYPE>`, `<!ELEMENT>`, `<!ATTLIST>`) and root checks.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dtd_compilation_and_validation() -> Result<()> {
    assert!(CompiledXmlSchema::compile("<!ELEMENT unclosed", "bad.dtd").is_err());
    assert!(CompiledXmlSchema::compile("<!DOCTYPE >", "empty.dtd").is_err());

    let dtd = r"<!DOCTYPE order [
        <!ELEMENT order (header, item+, extra*, note?)>
        <!ELEMENT header EMPTY>
        <!ELEMENT item (#PCDATA)>
        <!ELEMENT extra ANY>
        <!ELEMENT note (text | code)>
        <!ELEMENT text (#PCDATA)>
        <!ELEMENT code (#PCDATA)>
        <!ATTLIST order id CDATA #REQUIRED status (OPEN|CLOSED) #IMPLIED>
        <!ATTLIST phantom flag CDATA #IMPLIED>
    ]>";
    let schema = CompiledXmlSchema::compile(dtd, "order.dtd")?;
    assert_eq!(schema.kind, XmlSchemaKind::XmlDtd);
    assert_eq!(schema.expected_root.as_deref(), Some("order"));

    let ok = xml_parse_validating(
        r#"<order id="100" status="OPEN"><header/><item>pen</item><extra><anything/></extra><note><code>A1</code></note></order>"#,
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(ok.completion, XmlParseCompletion::Completed);

    let wrong_root = xml_parse_validating(
        "<invoice/>",
        &XmlParseOptions::new(),
        schema.clone(),
        |_| Ok(()),
    )?;
    assert_eq!(wrong_root.registers.xml_code, XMLSS_ERR_UNEXPECTED_ELEMENT);

    let bad_enum = xml_parse_validating(
        r#"<order id="100" status="PENDING"><header/><item>x</item></order>"#,
        &XmlParseOptions::new(),
        schema,
        |_| Ok(()),
    )?;
    assert_eq!(bad_enum.registers.xml_code, XMLSS_ERR_DATATYPE_FACET);
    Ok(())
}

/// Verifies `CobolXmlStreamParser` schema attachment, `WITH ENCODING 1140` EBCDIC transcoding,
/// `MemoryVfs`, and external file/`DDname` `coblang_rt_xml_parse_validated` C-ABI paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_abi_validating_and_with_encoding_1140() -> Result<()> {
    let _g = crate::lock_m20_process();
    reset_m20_state();
    set_force_memory_vfs_mode(false);

    // 1. Direct `CobolXmlStreamParser` with inline DOCTYPE internal subset + malformed schema error.
    let mut bad_p = CobolXmlStreamParser::new(String::from("t.cob"), 1, CobolXmlStreamMode::Xmlss);
    bad_p.attach_schema_text("", "empty.xsd");
    bad_p.feed_segment(b"<r/>");
    let first_ev = bad_p.next_event();
    assert_eq!(first_ev.as_ref().map(|e| e.event_name), Some("EXCEPTION"));

    let mut dt_p = CobolXmlStreamParser::new(String::from("t.cob"), 2, CobolXmlStreamMode::Compat);
    dt_p.feed_segment(b"<!DOCTYPE note [ <!ELEMENT note (#PCDATA)> ]><note>hi</note>");
    let mut saw_dt = false;
    while let Some(ev) = dt_p.next_event() {
        if ev.event_name == "DOCUMENT-TYPE-DECLARATION" {
            saw_dt = true;
        }
        let _ignored = dt_p.after_handler(0);
    }
    assert!(saw_dt);
    assert!(!dt_p.had_exception());

    // 2. C-ABI `WITH ENCODING 1140` (IBM1140 EBCDIC) + in-memory XSD validation (`schema_kind = 1`).
    let xsd = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"><xs:element name="amt" type="xs:integer"/></xs:schema>"#;
    let ebcdic_ok = encode_utf8_to_codepage(
        CodepageId::Ibm1140,
        "<amt>250</amt>",
        UnmappedCodepagePolicy::StrictError,
    )?;
    let sid = xml_parse_begin_slice(b"enc.cob", 10, 1);
    xml_parse_validated_slice(sid, 1140, 1, xsd);
    xml_parse_feed_slice(sid, &ebcdic_ok);
    while coblang_rt_m20_xml_parse_next(sid) == 1 {
        if coblang_rt_m20_xml_parse_after(sid) == 0 {
            break;
        }
    }
    assert_eq!(coblang_rt_m20_xml_parse_end(sid), 0);

    // Invalid XSD content encoded in IBM1140 triggers validation `EXCEPTION`.
    let ebcdic_bad = encode_utf8_to_codepage(
        CodepageId::Ibm1140,
        "<amt>NOT_AN_INT</amt>",
        UnmappedCodepagePolicy::StrictError,
    )?;
    let sid_bad = xml_parse_begin_slice(b"enc.cob", 12, 1);
    xml_parse_validated_slice(sid_bad, 1140, 1, xsd);
    xml_parse_feed_slice(sid_bad, &ebcdic_bad);
    while coblang_rt_m20_xml_parse_next(sid_bad) == 1 {
        if coblang_rt_m20_xml_parse_after(sid_bad) == 0 {
            break;
        }
    }
    assert_eq!(read_xml_code(), XMLSS_ERR_DATATYPE_FACET.raw());
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_bad), 1);

    // Unsupported CCSID (`99999`) triggers encoding `EXCEPTION`.
    let sid_unk = xml_parse_begin_slice(b"enc.cob", 15, 1);
    xml_parse_validated_slice(sid_unk, 99999, 0, b"");
    xml_parse_feed_slice(sid_unk, b"<amt>1</amt>");
    assert_eq!(coblang_rt_m20_xml_parse_next(sid_unk), 1);
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_unk), 1);

    // 3. External schema file via `MemoryVfs` (`schema_kind = 2`) and missing/empty file error paths.
    set_force_memory_vfs_mode(true);
    global_memory_vfs().reset_all();
    global_memory_vfs().mount_file(std::path::Path::new("vfs_amt.xsd"), xsd);

    let sid_vfs = xml_parse_begin_slice(b"vfs.cob", 20, 1);
    xml_parse_validated_slice(sid_vfs, 1208, 2, b"vfs_amt.xsd");
    xml_parse_feed_slice(sid_vfs, b"<amt>99</amt>");
    while coblang_rt_m20_xml_parse_next(sid_vfs) == 1 {
        if coblang_rt_m20_xml_parse_after(sid_vfs) == 0 {
            break;
        }
    }
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_vfs), 0);

    let sid_miss = xml_parse_begin_slice(b"vfs.cob", 22, 1);
    xml_parse_validated_slice(sid_miss, 0, 2, b"missing.xsd");
    xml_parse_feed_slice(sid_miss, b"<amt>99</amt>");
    let _ignored = coblang_rt_m20_xml_parse_next(sid_miss);
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_miss), 1);

    let sid_empty = xml_parse_begin_slice(b"vfs.cob", 24, 1);
    xml_parse_validated_slice(sid_empty, 0, 2, b"   ");
    xml_parse_feed_slice(sid_empty, b"<amt>99</amt>");
    let _ignored = coblang_rt_m20_xml_parse_next(sid_empty);
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_empty), 1);

    set_force_memory_vfs_mode(false);
    Ok(())
}

/// Covers remaining `XmlSimpleTypeRule` facet/lexical branches (`maxInclusive`-only, non-integer under
/// range facet, double-dot `xs:decimal`, and short month/day `xs:date` segments).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn xml_validate_simple_type_lexical_and_range_edge_branches() -> Result<()> {
    use coblang_xml_json::XmlSimpleTypeRule;

    let max_only_rule = XmlSimpleTypeRule {
        base: XmlPrimitiveType::String,
        max_inclusive_i64: Some(50),
        ..XmlSimpleTypeRule::default()
    };
    assert!(max_only_rule.validate_text("42"));
    assert!(!max_only_rule.validate_text("not-an-int"));

    let dec_rule = XmlSimpleTypeRule {
        base: XmlPrimitiveType::Decimal,
        ..XmlSimpleTypeRule::default()
    };
    assert!(!dec_rule.validate_text("12.34.56"));
    assert!(!dec_rule.validate_text("12x"));

    let date_rule = XmlSimpleTypeRule {
        base: XmlPrimitiveType::Date,
        ..XmlSimpleTypeRule::default()
    };
    assert!(!date_rule.validate_text("2025-1-02"));
    assert!(!date_rule.validate_text("2025-01-2"));
    core::hint::black_box(Ok(()))
}

/// Covers streaming `XmlSchemaValidator` event sequences on empty stacks, undeclared/unlisted elements
/// and attributes, `Sequence` unexpected children, and optional/empty `Choice` compositors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xml_schema_validator_streaming_edge_and_orphan_event_branches() -> Result<()> {
    use coblang_xml_json::XmlSchemaValidator;

    let root_only = CompiledXmlSchema::compile("<!DOCTYPE root>", "root_only.dtd")?;
    let mut v_empty_doc = XmlSchemaValidator::new(root_only.clone());
    assert_eq!(
        v_empty_doc.observe_event_name("END-OF-DOCUMENT", ""),
        Err(XMLSS_ERR_UNEXPECTED_ELEMENT)
    );

    let mut v_orphans = XmlSchemaValidator::new(root_only);
    assert!(
        v_orphans
            .observe_event_name("CONTENT-CHARACTERS", "x")
            .is_ok()
    );
    assert!(v_orphans.observe_event_name("ATTRIBUTE-NAME", "id").is_ok());
    assert!(
        v_orphans
            .observe_event_name("ATTRIBUTE-CHARACTERS", "1")
            .is_ok()
    );
    assert!(v_orphans.observe_event_name("END-OF-ELEMENT", "").is_ok());
    assert!(
        v_orphans
            .observe_event_name("START-OF-ELEMENT", "root")
            .is_ok()
    );
    assert!(
        v_orphans
            .observe_event_name("ATTRIBUTE-CHARACTERS", "stray")
            .is_ok()
    );
    assert!(
        v_orphans
            .observe_event_name("ATTRIBUTE-NAME", "unlisted_attr")
            .is_ok()
    );
    assert!(
        v_orphans
            .observe_event_name("ATTRIBUTE-CHARACTERS", "ok")
            .is_ok()
    );
    assert!(
        v_orphans
            .observe_event_name("START-OF-ELEMENT", "sub")
            .is_ok()
    );
    assert!(
        v_orphans
            .observe_event_name("END-OF-ELEMENT", "sub")
            .is_ok()
    );
    assert!(
        v_orphans
            .observe_event_name("END-OF-ELEMENT", "root")
            .is_ok()
    );
    Ok(())
}

/// Covers DTD undeclared attributes, `Sequence` unexpected children, and optional/empty `Choice` compositors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xml_schema_validator_dtd_attrs_sequence_and_choice_branches() -> Result<()> {
    use coblang_xml_json::XmlSchemaValidator;

    let multi_dtd = CompiledXmlSchema::compile(
        "<!ELEMENT r1 EMPTY><!ELEMENT r2 (a, b)><!ELEMENT opt (a? | b)>",
        "multi.dtd",
    )?;
    let mut v_no_exp_root = XmlSchemaValidator::new(multi_dtd.clone());
    assert!(
        v_no_exp_root
            .observe_event_name("END-OF-DOCUMENT", "")
            .is_ok()
    );

    let mut v_dtd = XmlSchemaValidator::new(multi_dtd);
    assert!(v_dtd.observe_event_name("START-OF-ELEMENT", "r1").is_ok());
    assert!(v_dtd.observe_event_name("ATTRIBUTE-NAME", "extra").is_ok());
    assert!(
        v_dtd
            .observe_event_name("ATTRIBUTE-CHARACTERS", "v")
            .is_ok()
    );
    assert!(v_dtd.observe_event_name("END-OF-ELEMENT", "r1").is_ok());

    let mut v_seq = XmlSchemaValidator::new(CompiledXmlSchema::compile(
        "<!ELEMENT r2 (a, b)>",
        "seq.dtd",
    )?);
    assert!(v_seq.observe_event_name("START-OF-ELEMENT", "r2").is_ok());
    assert_eq!(
        v_seq.observe_event_name("START-OF-ELEMENT", "unexpected"),
        Err(XMLSS_ERR_UNEXPECTED_ELEMENT)
    );

    let mut v_opt_choice = XmlSchemaValidator::new(CompiledXmlSchema::compile(
        "<!ELEMENT opt (a? | b)>",
        "opt_choice.dtd",
    )?);
    assert!(
        v_opt_choice
            .observe_event_name("START-OF-ELEMENT", "opt")
            .is_ok()
    );
    assert!(
        v_opt_choice
            .observe_event_name("END-OF-ELEMENT", "opt")
            .is_ok()
    );

    let empty_choice_xsd = CompiledXmlSchema::compile(
        r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
             <xs:element name="ec"><xs:complexType><xs:choice/></xs:complexType></xs:element>
           </xs:schema>"#,
        "empty_choice.xsd",
    )?;
    let mut v_ec = XmlSchemaValidator::new(empty_choice_xsd);
    assert!(v_ec.observe_event_name("START-OF-ELEMENT", "ec").is_ok());
    assert!(v_ec.observe_event_name("END-OF-ELEMENT", "ec").is_ok());
    Ok(())
}

/// Covers remaining XSD compiler & DTD parser edge branches (`element ref=`, nameless elements,
/// top-level compositors/attributes/simpleTypes, undefined type refs, `<!ATTLIST`-only DTDs, and malformed specs).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xsd_and_dtd_compiler_structural_edge_branches() -> Result<()> {
    let att_only = CompiledXmlSchema::compile("<!ATTLIST item code CDATA #REQUIRED>", "att.dtd")?;
    assert_eq!(att_only.kind, XmlSchemaKind::XmlDtd);
    assert!(att_only.elements.contains_key("item"));

    let dtd_edges = CompiledXmlSchema::compile(
        "<!DOCTYPE root[<!ELEMENT ><!ATTLIST ><!ELEMENT root BOGUS><!ELEMENT mix (#PCDATA | a | )>]>",
        "edges.dtd",
    )?;
    assert_eq!(dtd_edges.expected_root.as_deref(), Some("root"));
    assert!(dtd_edges.elements.contains_key("mix"));

    let dtd_unclosed_br =
        CompiledXmlSchema::compile("<!DOCTYPE root [ <!ELEMENT root EMPTY>", "unclosed_br.dtd")?;
    assert_eq!(dtd_unclosed_br.expected_root.as_deref(), Some("root"));

    let dtd_rev_brackets =
        CompiledXmlSchema::compile("<!DOCTYPE root ][><!ELEMENT root EMPTY>", "rev.dtd")?;
    assert_eq!(dtd_rev_brackets.expected_root.as_deref(), Some("root"));

    let xsd_edges = r#"
        <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
          <xs:sequence/>
          <xs:attribute name="globalAttr" type="tns:UnknownSimple"/>
          <xs:simpleType>
            <xs:restriction/>
            <xs:restriction base="tns:UnknownBase"/>
            <xs:minLength/>
            <xs:simpleType/>
          </xs:simpleType>
          <xs:element/>
          <xs:element name="inlineSimple">
            <xs:simpleType>
              <xs:restriction base="xs:integer"/>
            </xs:simpleType>
          </xs:element>
          <xs:element name="inlineComplex">
            <xs:complexType>
              <xs:sequence>
                <xs:element ref="inlineSimple"/>
              </xs:sequence>
              <xs:attribute name="a1">
                <xs:attribute name="nestedAttr"/>
              </xs:attribute>
            </xs:complexType>
          </xs:element>
          <xs:element name="unresolvedElem" type="tns:UndefinedType"/>
        </xs:schema>
    "#;
    let compiled = CompiledXmlSchema::compile(xsd_edges, "edges.xsd")?;
    assert_eq!(compiled.kind, XmlSchemaKind::W3cXsd);
    assert!(compiled.elements.contains_key("inlineSimple"));
    assert!(compiled.elements.contains_key("inlineComplex"));
    assert!(compiled.elements.contains_key("unresolvedElem"));

    let handler = |reg: &mut coblang_xml_json::XmlRegisters| -> Result<()> {
        _ = reg;
        Ok(())
    };
    let simple_dtd = CompiledXmlSchema::compile("<!DOCTYPE r [<!ELEMENT r EMPTY>]>", "r.dtd")?;
    let opts = XmlParseOptions::new();
    let ok_out = xml_parse_validating("<r/>", &opts, simple_dtd.clone(), handler)?;
    assert_ne!(ok_out.completion, XmlParseCompletion::Exception);
    let syn_out = xml_parse_validating("<r", &opts, simple_dtd.clone(), handler)?;
    assert_eq!(syn_out.completion, XmlParseCompletion::Exception);
    let val_out = xml_parse_validating("<bad/>", &opts, simple_dtd, handler)?;
    assert_eq!(val_out.completion, XmlParseCompletion::Exception);
    Ok(())
}

/// Verifies missing-required-attribute detection on `CONTENT-CHARACTERS` and `END-OF-ELEMENT`,
/// plus callback error propagation on validation `EXCEPTION` events.
///
/// # Errors
///
/// Returns `CoblangError` if schema compilation or expected-ok validation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn xsd_missing_required_attr_on_content_and_end_and_handler_err() -> Result<()> {
    let schema = compile_multi_compositor_test_xsd()?;
    let opts = XmlParseOptions::new();

    let on_content = xml_parse_validating("<bag>text</bag>", &opts, schema.clone(), |_| Ok(()))?;
    assert_eq!(on_content.completion, XmlParseCompletion::Exception);
    assert_eq!(
        on_content.registers.xml_code,
        XMLSS_ERR_MISSING_REQUIRED_ATTR
    );

    let on_end = xml_parse_validating("<bag/>", &opts, schema.clone(), |_| Ok(()))?;
    assert_eq!(on_end.completion, XmlParseCompletion::Exception);
    assert_eq!(on_end.registers.xml_code, XMLSS_ERR_MISSING_REQUIRED_ATTR);

    let handler_err = xml_parse_validating("<bag/>", &opts, schema, |reg| {
        if reg.xml_event == XmlEventKind::Exception {
            return Err(CoblangError::InvalidCli {
                message: String::from("exception callback error"),
            });
        }
        Ok(())
    });
    assert!(handler_err.is_err());
    Ok(())
}
