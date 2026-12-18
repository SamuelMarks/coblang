//! `#![forbid(unsafe_code)]` clean-room W3C XML Schema (`XSD`) and XML `DTD` validator for
//! streaming `XML PARSE ... VALIDATING WITH` (`Phase G5`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{CoblangError, Result};

use crate::types::{ByteCount, XmlCode, XmlEventKind};
use crate::xml_parse::{
    XmlParseCompletion, XmlParseOptions, XmlParseOutcome, XmlParseSession, XmlRegisters,
};

/// `XMLPARSE(XMLSS)` validation exception `XML-CODE` for an unexpected or undeclared element (`0x0018_6001`).
pub const XMLSS_ERR_UNEXPECTED_ELEMENT: XmlCode = XmlCode::new(0x0018_6001);
/// `XMLPARSE(XMLSS)` validation exception `XML-CODE` for a missing required attribute (`0x0018_6002`).
pub const XMLSS_ERR_MISSING_REQUIRED_ATTR: XmlCode = XmlCode::new(0x0018_6002);
/// `XMLPARSE(XMLSS)` validation exception `XML-CODE` for a prohibited or undeclared attribute (`0x0018_6003`).
pub const XMLSS_ERR_PROHIBITED_ATTR: XmlCode = XmlCode::new(0x0018_6003);
/// `XMLPARSE(XMLSS)` validation exception `XML-CODE` for child cardinality / compositor violation (`0x0018_6004`).
pub const XMLSS_ERR_CARDINALITY_VIOLATION: XmlCode = XmlCode::new(0x0018_6004);
/// `XMLPARSE(XMLSS)` validation exception `XML-CODE` for `xs:simpleType` datatype or facet failure (`0x0018_6005`).
pub const XMLSS_ERR_DATATYPE_FACET: XmlCode = XmlCode::new(0x0018_6005);

/// Classification of the schema grammar driving `XML PARSE ... VALIDATING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmlSchemaKind {
    /// W3C XML Schema Definition (`xs:schema` / `xsd:schema`).
    W3cXsd,
    /// XML 1.0 Document Type Definition (`<!DOCTYPE ...>` / `<!ELEMENT>` / `<!ATTLIST>`).
    XmlDtd,
}

/// Built-in W3C XML Schema primitive datatype enforced on element text and attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum XmlPrimitiveType {
    /// Unconstrained string (`xs:string` / `CDATA` / `#PCDATA`).
    #[default]
    String,
    /// Signed base-10 integer (`xs:integer` / `xs:int` / `xs:long`).
    Integer,
    /// Fixed-point decimal (`xs:decimal`).
    Decimal,
    /// XML boolean (`"true"`, `"false"`, `"1"`, `"0"`, `xs:boolean`).
    Boolean,
    /// ISO-8601 calendar date (`YYYY-MM-DD`, `xs:date`).
    Date,
}

impl XmlPrimitiveType {
    /// Parses a W3C `xs:*` / `xsd:*` type token into an [`XmlPrimitiveType`] (`None` for user-defined types).
    ///
    /// # Arguments
    ///
    /// * `raw` - Type attribute string (e.g. `"xs:integer"`).
    #[must_use]
    pub fn from_xsd_token(raw: &str) -> Option<Self> {
        let local = strip_xml_prefix(raw.trim());
        match local {
            "string" | "normalizedString" | "token" | "NCName" | "ID" => Some(Self::String),
            "integer" | "int" | "long" | "short" | "positiveInteger" | "nonNegativeInteger" => {
                Some(Self::Integer)
            }
            "decimal" => Some(Self::Decimal),
            "boolean" => Some(Self::Boolean),
            "date" => Some(Self::Date),
            _ => None,
        }
    }
}

/// Value restriction facets compiled from `<xs:simpleType><xs:restriction ...>` or DTD enumerations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct XmlSimpleTypeRule {
    /// Base primitive datatype (`xs:string`, `xs:integer`, `xs:decimal`, `xs:boolean`, `xs:date`).
    pub base: XmlPrimitiveType,
    /// Minimum character count (`xs:minLength`).
    pub min_length: Option<usize>,
    /// Maximum character count (`xs:maxLength`).
    pub max_length: Option<usize>,
    /// Closed set of permitted string literals (`xs:enumeration` or DTD `(a|b)`).
    pub enumerations: Vec<String>,
    /// Inclusive lower integer/decimal bound (`xs:minInclusive` scaled or integer text).
    pub min_inclusive_i64: Option<i64>,
    /// Inclusive upper integer/decimal bound (`xs:maxInclusive`).
    pub max_inclusive_i64: Option<i64>,
}

impl XmlSimpleTypeRule {
    /// Validates `value` against `self.base` and all configured facets.
    ///
    /// # Arguments
    ///
    /// * `value` - Decoded attribute or element character content.
    #[must_use]
    pub fn validate_text(&self, value: &str) -> bool {
        let trimmed = value.trim();
        let ok_base = match self.base {
            XmlPrimitiveType::String => true,
            XmlPrimitiveType::Integer => parse_xml_integer(trimmed).is_some(),
            XmlPrimitiveType::Decimal => is_valid_xml_decimal(trimmed),
            XmlPrimitiveType::Boolean => matches!(trimmed, "true" | "false" | "1" | "0"),
            XmlPrimitiveType::Date => is_valid_iso_date(trimmed),
        };
        if !ok_base {
            return false;
        }
        let char_len = value.chars().count();
        if self.min_length.is_some_and(|min_l| char_len < min_l) {
            return false;
        }
        if self.max_length.is_some_and(|max_l| char_len > max_l) {
            return false;
        }
        if !self.enumerations.is_empty()
            && !self.enumerations.iter().any(|e| e == value || e == trimmed)
        {
            return false;
        }
        if self.min_inclusive_i64.is_some() || self.max_inclusive_i64.is_some() {
            let Some(num) = parse_xml_integer(trimmed) else {
                return false;
            };
            if self.min_inclusive_i64.is_some_and(|lo| num < lo) {
                return false;
            }
            if self.max_inclusive_i64.is_some_and(|hi| num > hi) {
                return false;
            }
        }
        true
    }
}

/// Attribute occurrence requirement (`xs:attribute use="..."` / DTD `#REQUIRED` / `#IMPLIED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XmlAttributeUse {
    /// Attribute may be omitted (`use="optional"` / `#IMPLIED`).
    Optional,
    /// Attribute must appear on every instance of the element (`use="required"` / `#REQUIRED`).
    Required,
    /// Attribute is explicitly forbidden (`use="prohibited"`).
    Prohibited,
}

/// Compiled rule for a single XML attribute on an element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlAttributeRule {
    /// Local attribute name.
    pub name: String,
    /// Presence policy (`Optional`, `Required`, `Prohibited`).
    pub usage: XmlAttributeUse,
    /// Value datatype and facet constraints.
    pub value_type: XmlSimpleTypeRule,
}

/// Child-element compositor model (`xs:sequence`, `xs:choice`, `xs:all`, `EMPTY`, or `ANY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum XmlCompositorKind {
    /// Any child elements allowed (`ANY` or unconstrained).
    #[default]
    Any,
    /// Zero child elements allowed (`EMPTY` or simple-content leaf).
    EmptyLeaf,
    /// Ordered child particles (`xs:sequence` or DTD `(a, b, c)`).
    Sequence,
    /// Exactly one branch selected (`xs:choice` or DTD `(a | b)`).
    Choice,
    /// Unordered bag of particles each at most `max_occurs` (`xs:all`).
    All,
}

/// Cardinality rule for a single child element particle inside a parent [`XmlElementRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlChildParticle {
    /// Local name of the child element.
    pub name: String,
    /// Minimum required occurrences (`minOccurs`, default `1`).
    pub min_occurs: usize,
    /// Maximum allowed occurrences (`None` = `"unbounded"`).
    pub max_occurs: Option<usize>,
}

/// Compiled schema rule for an XML element declaration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct XmlElementRule {
    /// Local element name.
    pub name: String,
    /// Child-element compositor (`Sequence`, `Choice`, `All`, `EmptyLeaf`, or `Any`).
    pub compositor: XmlCompositorKind,
    /// Declared child particles.
    pub children: Vec<XmlChildParticle>,
    /// Declared attributes keyed by local name.
    pub attributes: BTreeMap<String, XmlAttributeRule>,
    /// Whether undeclared attributes are rejected (`true` for XSD complex types / strict DTDs).
    pub reject_undeclared_attrs: bool,
    /// Optional simple-content value rule when `children` is empty.
    pub text_type: Option<XmlSimpleTypeRule>,
}

/// Compiled W3C XSD or XML DTD grammar ready for streaming event validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledXmlSchema {
    /// Detected grammar flavor (`W3cXsd` vs `XmlDtd`).
    pub kind: XmlSchemaKind,
    /// Optional constrained root element name (`<!DOCTYPE root ...>` or single global `xs:element`).
    pub expected_root: Option<String>,
    /// Named simple types (`<xs:simpleType name="...">`).
    pub simple_types: BTreeMap<String, XmlSimpleTypeRule>,
    /// Element declarations keyed by local element name.
    pub elements: BTreeMap<String, XmlElementRule>,
}

impl CompiledXmlSchema {
    /// Auto-detects and compiles a W3C XML Schema (`xs:schema`) or XML DTD (`<!ELEMENT>` / `<!DOCTYPE>`) text.
    ///
    /// # Arguments
    ///
    /// * `schema_text` - Raw `UTF-8` XSD or DTD document text.
    /// * `schema_label` - Display filename or identifier for [`CoblangError::XmlSchemaValidation`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::XmlSchemaValidation`] if `schema_text` is empty or syntactically malformed.
    pub fn compile(schema_text: &str, schema_label: &str) -> Result<Self> {
        let trimmed = schema_text.trim();
        if trimmed.is_empty() {
            return Err(CoblangError::XmlSchemaValidation {
                schema_label: String::from(schema_label),
                line: coblang_common::LineNumber::ONE,
                reason: String::from("empty XML schema or DTD specification"),
            });
        }
        if trimmed.contains("<!ELEMENT")
            || trimmed.contains("<!ATTLIST")
            || trimmed.starts_with("<!DOCTYPE")
        {
            compile_dtd_schema(trimmed, schema_label)
        } else {
            compile_xsd_schema(trimmed, schema_label)
        }
    }
}

/// Active per-open-element validation frame on [`XmlSchemaValidator`]'s stack.
#[derive(Debug, Clone)]
struct OpenElementFrame {
    /// Local element name.
    name: String,
    ///Seen attribute names on the current start tag.
    seen_attrs: BTreeSet<String>,
    /// Pending attribute name awaiting `ATTRIBUTE-CHARACTERS`.
    pending_attr: Option<String>,
    /// Whether start-tag attribute completeness has already been verified.
    attrs_finalized: bool,
    /// Accumulated `CONTENT-CHARACTERS` text for simple-content elements.
    text_buf: String,
    /// Observed counts per child element name, in encounter order.
    child_counts: BTreeMap<String, usize>,
    /// Highest matched particle index in `XmlCompositorKind::Sequence`.
    seq_cursor: usize,
    /// Total child element occurrences under `XmlCompositorKind::Choice`.
    choice_total: usize,
}

/// Streaming validator consuming [`XmlRegisters`] events in lockstep with [`XmlParseSession`].
#[derive(Debug, Clone)]
pub struct XmlSchemaValidator {
    /// Compiled XSD or DTD schema.
    schema: CompiledXmlSchema,
    /// Open ancestor element stack.
    stack: Vec<OpenElementFrame>,
    /// Whether at least one root element was encountered.
    saw_root: bool,
}

impl XmlSchemaValidator {
    /// Constructs a new streaming [`XmlSchemaValidator`] bound to `schema`.
    ///
    /// # Arguments
    ///
    /// * `schema` - Compiled [`CompiledXmlSchema`].
    #[must_use]
    pub const fn new(schema: CompiledXmlSchema) -> Self {
        Self {
            schema,
            stack: Vec::new(),
            saw_root: false,
        }
    }

    /// Validates a single [`XmlRegisters`] event, returning `Err(XmlCode)` on schema violation.
    ///
    /// # Arguments
    ///
    /// * `reg` - Current streaming [`XmlRegisters`] snapshot.
    ///
    /// # Errors
    ///
    /// Returns the `XMLPARSE(XMLSS)` [`XmlCode`] exception code on the first schema violation.
    pub fn observe_event(&mut self, reg: &XmlRegisters) -> core::result::Result<(), XmlCode> {
        self.observe_event_name(reg.xml_event.as_cobol_str(), &reg.xml_text)
    }

    /// Validates a raw COBOL `XML-EVENT` token and `XML-TEXT` payload, returning `Err(XmlCode)` on violation.
    ///
    /// # Arguments
    ///
    /// * `event_name` - Canonical uppercase COBOL `XML-EVENT` name (e.g. `"START-OF-ELEMENT"`).
    /// * `xml_text` - Decoded `XML-TEXT` payload for this event.
    ///
    /// # Errors
    ///
    /// Returns the `XMLPARSE(XMLSS)` [`XmlCode`] exception code on the first schema violation.
    pub fn observe_event_name(
        &mut self,
        event_name: &str,
        xml_text: &str,
    ) -> core::result::Result<(), XmlCode> {
        match event_name {
            "START-OF-ELEMENT" => self.on_start_element(xml_text),
            "ATTRIBUTE-NAME" => self.on_attribute_name(xml_text),
            "ATTRIBUTE-CHARACTERS" => self.on_attribute_value(xml_text),
            "CONTENT-CHARACTERS" => {
                self.finalize_top_attributes()?;
                if let Some(top) = self.stack.last_mut() {
                    top.text_buf.push_str(xml_text);
                }
                Ok(())
            }
            "END-OF-ELEMENT" => self.on_end_element(),
            "END-OF-DOCUMENT" => {
                if !self.saw_root && self.schema.expected_root.is_some() {
                    Err(XMLSS_ERR_UNEXPECTED_ELEMENT)
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }

    /// Handles `START-OF-ELEMENT`: checks root/parent compositor transitions and pushes a new frame.
    ///
    /// # Arguments
    ///
    /// * `raw_name` - Element `XML-TEXT` name.
    ///
    /// # Errors
    ///
    /// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
    fn on_start_element(&mut self, raw_name: &str) -> std::result::Result<(), XmlCode> {
        self.finalize_top_attributes()?;
        let local = String::from(strip_xml_prefix(raw_name.trim()));
        if let Some(parent_frame) = self.stack.last_mut() {
            Self::record_child_on_parent(&self.schema, parent_frame, &local)?;
        } else {
            self.saw_root = true;
            if let Some(exp) = &self.schema.expected_root
                && exp != &local
            {
                return Err(XMLSS_ERR_UNEXPECTED_ELEMENT);
            }
            if !self.schema.elements.is_empty() && !self.schema.elements.contains_key(&local) {
                return Err(XMLSS_ERR_UNEXPECTED_ELEMENT);
            }
        }
        self.stack.push(OpenElementFrame {
            name: local,
            seen_attrs: BTreeSet::new(),
            pending_attr: None,
            attrs_finalized: false,
            text_buf: String::new(),
            child_counts: BTreeMap::new(),
            seq_cursor: 0,
            choice_total: 0,
        });
        Ok(())
    }

    /// Validates that `child_name` is permitted at the current position of `parent_frame`.
    ///
    /// # Arguments
    ///
    /// * `schema` - Active [`CompiledXmlSchema`].
    /// * `parent_frame` - Mutable frame of the enclosing parent element.
    /// * `child_name` - Local name of the newly opened child element.
    ///
    /// # Errors
    ///
    /// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
    fn record_child_on_parent(
        schema: &CompiledXmlSchema,
        parent_frame: &mut OpenElementFrame,
        child_name: &str,
    ) -> std::result::Result<(), XmlCode> {
        let Some(parent_rule) = schema.elements.get(&parent_frame.name) else {
            return Ok(());
        };
        match parent_rule.compositor {
            XmlCompositorKind::Any => Ok(()),
            XmlCompositorKind::EmptyLeaf => Err(XMLSS_ERR_UNEXPECTED_ELEMENT),
            XmlCompositorKind::Sequence => {
                let mut matched_idx = None;
                for (idx, part) in parent_rule.children.iter().enumerate() {
                    if idx >= parent_frame.seq_cursor && part.name == child_name {
                        matched_idx = Some((idx, part.max_occurs));
                        break;
                    }
                }
                let Some((idx, max_occ)) = matched_idx else {
                    return Err(XMLSS_ERR_UNEXPECTED_ELEMENT);
                };
                if idx > parent_frame.seq_cursor {
                    for skipped in parent_rule
                        .children
                        .iter()
                        .take(idx)
                        .skip(parent_frame.seq_cursor)
                    {
                        let cnt = parent_frame
                            .child_counts
                            .get(&skipped.name)
                            .copied()
                            .unwrap_or(0);
                        if cnt < skipped.min_occurs {
                            return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                        }
                    }
                }
                parent_frame.seq_cursor = idx;
                let entry = parent_frame
                    .child_counts
                    .entry(String::from(child_name))
                    .or_insert(0);
                *entry += 1;
                if max_occ.is_some_and(|m| *entry > m) {
                    return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                }
                Ok(())
            }
            XmlCompositorKind::Choice => {
                let Some(part) = parent_rule.children.iter().find(|p| p.name == child_name) else {
                    return Err(XMLSS_ERR_UNEXPECTED_ELEMENT);
                };
                if parent_frame.choice_total > 0
                    && !parent_frame.child_counts.contains_key(child_name)
                {
                    return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                }
                parent_frame.choice_total += 1;
                let entry = parent_frame
                    .child_counts
                    .entry(String::from(child_name))
                    .or_insert(0);
                *entry += 1;
                if part.max_occurs.is_some_and(|m| *entry > m) {
                    return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                }
                Ok(())
            }
            XmlCompositorKind::All => {
                let Some(part) = parent_rule.children.iter().find(|p| p.name == child_name) else {
                    return Err(XMLSS_ERR_UNEXPECTED_ELEMENT);
                };
                let entry = parent_frame
                    .child_counts
                    .entry(String::from(child_name))
                    .or_insert(0);
                *entry += 1;
                if part.max_occurs.is_some_and(|m| *entry > m) {
                    return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                }
                Ok(())
            }
        }
    }

    /// Checks `ATTRIBUTE-NAME` against prohibited/undeclared attribute rules on the open start tag.
    ///
    /// # Arguments
    ///
    /// * `raw_attr` - Attribute `XML-TEXT` name.
    ///
    /// # Errors
    ///
    /// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
    fn on_attribute_name(&mut self, raw_attr: &str) -> std::result::Result<(), XmlCode> {
        let local = String::from(strip_xml_prefix(raw_attr.trim()));
        let Some(top) = self.stack.last_mut() else {
            return Ok(());
        };
        if let Some(rule) = self.schema.elements.get(&top.name) {
            if let Some(attr_rule) = rule.attributes.get(&local) {
                if attr_rule.usage == XmlAttributeUse::Prohibited {
                    return Err(XMLSS_ERR_PROHIBITED_ATTR);
                }
            } else if rule.reject_undeclared_attrs {
                return Err(XMLSS_ERR_PROHIBITED_ATTR);
            }
        }
        top.seen_attrs.insert(local.clone());
        top.pending_attr = Some(local);
        Ok(())
    }

    /// Validates `ATTRIBUTE-CHARACTERS` against the pending attribute's [`XmlSimpleTypeRule`].
    ///
    /// # Arguments
    ///
    /// * `val` - Decoded attribute value text.
    ///
    /// # Errors
    ///
    /// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
    fn on_attribute_value(&mut self, val: &str) -> std::result::Result<(), XmlCode> {
        let Some(top) = self.stack.last_mut() else {
            return Ok(());
        };
        let Some(attr_name) = top.pending_attr.take() else {
            return Ok(());
        };
        if let Some(elem_rule) = self.schema.elements.get(&top.name)
            && let Some(attr_rule) = elem_rule.attributes.get(&attr_name)
            && !attr_rule.value_type.validate_text(val)
        {
            return Err(XMLSS_ERR_DATATYPE_FACET);
        }
        Ok(())
    }

    /// Ensures all `XmlAttributeUse::Required` attributes appeared on the top element's start tag.
    ///
    /// # Errors
    ///
    /// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
    fn finalize_top_attributes(&mut self) -> std::result::Result<(), XmlCode> {
        let Some(top) = self.stack.last_mut() else {
            return Ok(());
        };
        if top.attrs_finalized {
            return Ok(());
        }
        top.attrs_finalized = true;
        if let Some(rule) = self.schema.elements.get(&top.name) {
            for (attr_name, attr_rule) in &rule.attributes {
                if attr_rule.usage == XmlAttributeUse::Required
                    && !top.seen_attrs.contains(attr_name)
                {
                    return Err(XMLSS_ERR_MISSING_REQUIRED_ATTR);
                }
            }
        }
        Ok(())
    }

    /// Finalizes `END-OF-ELEMENT`: verifies required attributes, child `minOccurs`, and simple-content facets.
    ///
    /// # Errors
    ///
    /// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
    fn on_end_element(&mut self) -> std::result::Result<(), XmlCode> {
        self.finalize_top_attributes()?;
        let Some(frame) = self.stack.pop() else {
            return Ok(());
        };
        let Some(rule) = self.schema.elements.get(&frame.name) else {
            return Ok(());
        };
        match rule.compositor {
            XmlCompositorKind::Sequence | XmlCompositorKind::All => {
                for part in &rule.children {
                    let cnt = frame.child_counts.get(&part.name).copied().unwrap_or(0);
                    if cnt < part.min_occurs {
                        return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                    }
                }
            }
            XmlCompositorKind::Choice => {
                let allows_empty = rule.children.iter().any(|p| p.min_occurs == 0);
                if frame.choice_total == 0 && !allows_empty && !rule.children.is_empty() {
                    return Err(XMLSS_ERR_CARDINALITY_VIOLATION);
                }
            }
            XmlCompositorKind::EmptyLeaf | XmlCompositorKind::Any => {}
        }
        if let Some(text_rule) = &rule.text_type
            && !text_rule.validate_text(&frame.text_buf)
        {
            return Err(XMLSS_ERR_DATATYPE_FACET);
        }
        Ok(())
    }
}

/// Non-generic core implementation of [`xml_parse_validating`] operating on a dynamic callback.
///
/// # Arguments
///
/// * `xml_doc` - Decoded `UTF-8` XML document text.
/// * `options` - [`XmlParseOptions`] (`XmlNamespaceMode`).
/// * `schema` - Compiled [`CompiledXmlSchema`] (`XSD` or `DTD`).
/// * `handler` - Dynamic callback invoked for each event (`PROCESSING PROCEDURE`).
///
/// # Errors
///
/// Propagates callback [`CoblangError`]s.
fn xml_parse_validating_dyn(
    xml_doc: &str,
    options: &XmlParseOptions,
    schema: CompiledXmlSchema,
    handler: &mut dyn FnMut(&mut XmlRegisters) -> Result<()>,
) -> Result<XmlParseOutcome> {
    let mut session = XmlParseSession::new(xml_doc, options.clone());
    let mut validator = XmlSchemaValidator::new(schema);
    let mut code = XmlCode::ZERO;

    while let Some(mut reg) = session.next_event(code) {
        if reg.xml_event != XmlEventKind::Exception
            && let Err(val_code) = validator.observe_event(&reg)
        {
            let mut exc_reg = XmlRegisters::from_parts(
                XmlEventKind::Exception,
                val_code,
                reg.xml_text,
                reg.xml_namespace,
                reg.xml_namespace_prefix,
            );
            handler(&mut exc_reg)?;
            return Ok(XmlParseOutcome {
                completion: XmlParseCompletion::Exception,
                registers: exc_reg,
                processed_bytes: ByteCount::new(xml_doc.len()),
            });
        }
        handler(&mut reg)?;
        code = reg.xml_code;
    }
    Ok(session.into_outcome())
}

/// Runs streaming `XML PARSE ... VALIDATING` over `xml_doc` against `schema`, delivering events to `handler`.
///
/// # Arguments
///
/// * `xml_doc` - Decoded `UTF-8` XML document text.
/// * `options` - [`XmlParseOptions`] (`XmlNamespaceMode`).
/// * `schema` - Compiled [`CompiledXmlSchema`] (`XSD` or `DTD`).
/// * `handler` - Callback invoked for each event (`PROCESSING PROCEDURE`).
///
/// # Errors
///
/// Propagates callback [`CoblangError`]s.
pub fn xml_parse_validating<F>(
    xml_doc: &str,
    options: &XmlParseOptions,
    schema: CompiledXmlSchema,
    mut handler: F,
) -> Result<XmlParseOutcome>
where
    F: FnMut(&mut XmlRegisters) -> Result<()>,
{
    xml_parse_validating_dyn(xml_doc, options, schema, &mut handler)
}

/// Pending `<xs:element ...>` entry on [`XsdCompilerState`]'s open-declaration stack.
#[derive(Debug)]
struct PendingXsdElement {
    /// Element rule under construction.
    rule: XmlElementRule,
    /// Optional `type="..."` `QName` attribute for deferred resolution.
    type_ref: Option<String>,
    /// Particle `minOccurs`.
    min_occurs: usize,
    /// Particle `maxOccurs` (`None` = `unbounded`).
    max_occurs: Option<usize>,
    /// `true` when declared directly beneath `<xs:schema>`.
    is_global: bool,
}

/// Mutable state machine compiling a W3C `<xs:schema>` event stream into [`CompiledXmlSchema`].
#[derive(Debug, Default)]
struct XsdCompilerState {
    /// Named `<xs:simpleType name="...">` definitions.
    simple_types: BTreeMap<String, XmlSimpleTypeRule>,
    /// Named `<xs:complexType name="...">` definitions.
    complex_types: BTreeMap<String, XmlElementRule>,
    /// Compiled element rules keyed by local name.
    elements: BTreeMap<String, XmlElementRule>,
    /// Deferred `element_name -> referenced_type_local_name` map for forward type references.
    deferred_elem_types: BTreeMap<String, String>,
    /// Global element names eligible as document root.
    root_candidates: Vec<String>,
    /// Whether `<xs:schema>` was observed.
    saw_schema_root: bool,
    /// Stack of open XSD tag local names.
    tag_stack: Vec<String>,
    /// Stack of open `<xs:element>` builders.
    elem_stack: Vec<PendingXsdElement>,
    /// Stack of open named `<xs:complexType name="...">` builders.
    complex_stack: Vec<(String, XmlElementRule)>,
    /// Active `<xs:simpleType>` under construction.
    current_simple: Option<(Option<String>, XmlSimpleTypeRule)>,
    /// Active `<xs:attribute>` under construction.
    pending_attr: Option<XmlAttributeRule>,
    /// Attributes collected on the most-recently opened XSD start tag.
    cur_tag_attrs: BTreeMap<String, String>,
    /// Whether `cur_tag_attrs` for the top `tag_stack` entry has already been applied.
    top_tag_applied: bool,
    /// Attribute name awaiting its `ATTRIBUTE-CHARACTERS` event.
    last_attr_key: String,
}

impl XsdCompilerState {
    /// Flushes `self.cur_tag_attrs` for the currently open XSD tag if not yet applied.
    fn flush_open_tag_if_needed(&mut self) {
        if self.top_tag_applied {
            return;
        }
        let Some(tag) = self.tag_stack.last().cloned() else {
            return;
        };
        self.top_tag_applied = true;
        self.apply_open_tag(&tag);
        self.cur_tag_attrs.clear();
    }

    /// Applies attributes of an opening `<xs:*>` tag (`schema`, `element`, `complexType`, `sequence`, etc.).
    ///
    /// # Arguments
    ///
    /// * `tag` - Local XSD tag name.
    fn apply_open_tag(&mut self, tag: &str) {
        match tag {
            "schema" => self.saw_schema_root = true,
            "element" => self.open_element_tag(),
            "complexType" => {
                if let Some(name) = self.cur_tag_attrs.get("name").cloned() {
                    self.complex_stack.push((
                        name.clone(),
                        XmlElementRule {
                            name,
                            compositor: XmlCompositorKind::EmptyLeaf,
                            children: Vec::new(),
                            attributes: BTreeMap::new(),
                            reject_undeclared_attrs: true,
                            text_type: None,
                        },
                    ));
                }
            }
            "sequence" | "choice" | "all" => {
                let comp = match tag {
                    "choice" => XmlCompositorKind::Choice,
                    "all" => XmlCompositorKind::All,
                    _ => XmlCompositorKind::Sequence,
                };
                if let Some((_, c_rule)) = self.complex_stack.last_mut() {
                    c_rule.compositor = comp;
                } else if let Some(pe) = self.elem_stack.last_mut() {
                    pe.rule.compositor = comp;
                }
            }
            "attribute" => self.open_attribute_tag(),
            "simpleType" => {
                let st_name = self.cur_tag_attrs.get("name").cloned();
                self.current_simple = Some((st_name, XmlSimpleTypeRule::default()));
            }
            "restriction" => {
                if let (Some((_, st)), Some(base_str)) =
                    (self.current_simple.as_mut(), self.cur_tag_attrs.get("base"))
                    && let Some(prim) = XmlPrimitiveType::from_xsd_token(base_str)
                {
                    st.base = prim;
                }
            }
            "minLength" | "maxLength" | "enumeration" | "minInclusive" | "maxInclusive" => {
                self.apply_facet_tag(tag);
            }
            _ => {}
        }
    }

    /// Pushes a [`PendingXsdElement`] onto `self.elem_stack` for named or `ref` `<xs:element>` tags.
    fn open_element_tag(&mut self) {
        let name = self
            .cur_tag_attrs
            .get("name")
            .or_else(|| self.cur_tag_attrs.get("ref"))
            .cloned()
            .unwrap_or_default();
        if name.is_empty() {
            return;
        }
        let type_ref = self.cur_tag_attrs.get("type").cloned();
        let min_occurs = self
            .cur_tag_attrs
            .get("minOccurs")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1);
        let max_occurs = match self.cur_tag_attrs.get("maxOccurs").map(String::as_str) {
            Some("unbounded") => None,
            Some(raw) => Some(raw.parse::<usize>().unwrap_or(1)),
            None => Some(1),
        };
        let is_global = self.elem_stack.is_empty() && self.complex_stack.is_empty();
        let mut rule = XmlElementRule {
            name,
            compositor: XmlCompositorKind::EmptyLeaf,
            children: Vec::new(),
            attributes: BTreeMap::new(),
            reject_undeclared_attrs: true,
            text_type: None,
        };
        if let Some(ref tref) = type_ref
            && let Some(prim) = XmlPrimitiveType::from_xsd_token(tref)
        {
            rule.text_type = Some(XmlSimpleTypeRule {
                base: prim,
                ..XmlSimpleTypeRule::default()
            });
        }
        self.elem_stack.push(PendingXsdElement {
            rule,
            type_ref,
            min_occurs,
            max_occurs,
            is_global,
        });
    }

    /// Initializes `self.pending_attr` from `<xs:attribute ...>` attributes.
    fn open_attribute_tag(&mut self) {
        let name = self.cur_tag_attrs.get("name").cloned().unwrap_or_default();
        let usage = match self.cur_tag_attrs.get("use").map(String::as_str) {
            Some("required") => XmlAttributeUse::Required,
            Some("prohibited") => XmlAttributeUse::Prohibited,
            _ => XmlAttributeUse::Optional,
        };
        let mut value_type = XmlSimpleTypeRule::default();
        if let Some(tref) = self.cur_tag_attrs.get("type") {
            if let Some(prim) = XmlPrimitiveType::from_xsd_token(tref) {
                value_type.base = prim;
            } else if let Some(st) = self.simple_types.get(strip_xml_prefix(tref)) {
                value_type = st.clone();
            }
        }
        self.pending_attr = Some(XmlAttributeRule {
            name,
            usage,
            value_type,
        });
    }

    /// Applies an `<xs:minLength|maxLength|enumeration|minInclusive|maxInclusive value="..."/>` facet.
    ///
    /// # Arguments
    ///
    /// * `tag` - Facet local tag name.
    fn apply_facet_tag(&mut self, tag: &str) {
        if let (Some((_, st)), Some(val)) = (
            self.current_simple.as_mut(),
            self.cur_tag_attrs.get("value"),
        ) {
            match tag {
                "minLength" => st.min_length = val.parse::<usize>().ok(),
                "maxLength" => st.max_length = val.parse::<usize>().ok(),
                "enumeration" => st.enumerations.push(val.clone()),
                "minInclusive" => st.min_inclusive_i64 = parse_xml_integer(val),
                _ => st.max_inclusive_i64 = parse_xml_integer(val),
            }
        }
    }

    /// Reduces a closing `</xs:*>` tag (`simpleType`, `attribute`, `complexType`, `element`).
    ///
    /// # Arguments
    ///
    /// * `closing` - Local name of the closing XSD tag.
    fn close_tag(&mut self, closing: &str) {
        match closing {
            "simpleType" => {
                if let Some((opt_name, st)) = self.current_simple.take() {
                    if let Some(name) = opt_name {
                        self.simple_types.insert(name, st);
                    } else if let Some(attr) = self.pending_attr.as_mut() {
                        attr.value_type = st;
                    } else if let Some(pe) = self.elem_stack.last_mut() {
                        pe.rule.text_type = Some(st);
                    }
                }
            }
            "attribute" => {
                if let Some(attr) = self.pending_attr.take() {
                    if let Some((_, c_rule)) = self.complex_stack.last_mut() {
                        c_rule.attributes.insert(attr.name.clone(), attr);
                    } else if let Some(pe) = self.elem_stack.last_mut() {
                        pe.rule.attributes.insert(attr.name.clone(), attr);
                    }
                }
            }
            "complexType" => {
                if let Some((cname, crule)) = self.complex_stack.pop() {
                    self.complex_types.insert(cname, crule);
                }
            }
            "element" => {
                if let Some(pe) = self.elem_stack.pop() {
                    let particle = XmlChildParticle {
                        name: pe.rule.name.clone(),
                        min_occurs: pe.min_occurs,
                        max_occurs: pe.max_occurs,
                    };
                    if let Some((_, c_parent)) = self.complex_stack.last_mut() {
                        c_parent.children.push(particle);
                    } else if let Some(e_parent) = self.elem_stack.last_mut() {
                        e_parent.rule.children.push(particle);
                    }
                    if pe.is_global {
                        self.root_candidates.push(pe.rule.name.clone());
                    }
                    if let Some(tref) = pe.type_ref
                        && XmlPrimitiveType::from_xsd_token(&tref).is_none()
                    {
                        self.deferred_elem_types
                            .insert(pe.rule.name.clone(), String::from(strip_xml_prefix(&tref)));
                    } else {
                        let _ignored = self.deferred_elem_types.remove(&pe.rule.name);
                    }
                    self.elements.insert(pe.rule.name.clone(), pe.rule);
                }
            }
            _ => {}
        }
    }

    /// Resolves named `simpleType` and `complexType` references on `<xs:element type="...">` entries.
    fn resolve_forward_types(&mut self) {
        for (elem_name, rule) in &mut self.elements {
            if let Some(type_local) = self.deferred_elem_types.get(elem_name) {
                if let Some(ct) = self.complex_types.get(type_local) {
                    rule.compositor = ct.compositor;
                    rule.children.clone_from(&ct.children);
                    rule.attributes.clone_from(&ct.attributes);
                } else if let Some(st) = self.simple_types.get(type_local) {
                    rule.text_type = Some(st.clone());
                }
            }
        }
    }
}

/// Compiles a W3C XML Schema (`<xs:schema ...>`) document into a [`CompiledXmlSchema`].
///
/// # Arguments
///
/// * `xsd` - Trimmed `UTF-8` XML Schema document.
/// * `schema_label` - Schema filename/label for diagnostics.
///
/// # Errors
///
/// Returns [`CoblangError::XmlSchemaValidation`] if `xsd` is not well-formed XML or lacks `<*:schema>`.
fn compile_xsd_schema(xsd: &str, schema_label: &str) -> Result<CompiledXmlSchema> {
    let mut session = XmlParseSession::new(xsd, XmlParseOptions::new());
    let mut st = XsdCompilerState::default();

    while let Some(ev) = session.next_event(XmlCode::ZERO) {
        match ev.xml_event {
            XmlEventKind::Exception => {
                return Err(CoblangError::XmlSchemaValidation {
                    schema_label: String::from(schema_label),
                    line: coblang_common::LineNumber::ONE,
                    reason: format!("malformed XSD XML markup (code {})", ev.xml_code.raw()),
                });
            }
            XmlEventKind::StartOfElement => {
                st.flush_open_tag_if_needed();
                st.cur_tag_attrs.clear();
                st.top_tag_applied = false;
                st.tag_stack
                    .push(String::from(strip_xml_prefix(ev.xml_text.trim())));
            }
            XmlEventKind::AttributeName => {
                st.last_attr_key = String::from(strip_xml_prefix(ev.xml_text.trim()));
            }
            XmlEventKind::AttributeCharacters => {
                let k = core::mem::take(&mut st.last_attr_key);
                st.cur_tag_attrs.insert(k, ev.xml_text);
            }
            XmlEventKind::EndOfElement => {
                st.flush_open_tag_if_needed();
                let closing = st.tag_stack.pop().unwrap_or_default();
                st.close_tag(&closing);
            }
            _ => {}
        }
    }
    if !st.saw_schema_root {
        return Err(CoblangError::XmlSchemaValidation {
            schema_label: String::from(schema_label),
            line: coblang_common::LineNumber::ONE,
            reason: String::from("missing <xs:schema> root element"),
        });
    }
    st.resolve_forward_types();
    let expected_root = if st.root_candidates.len() == 1 {
        st.root_candidates.first().cloned()
    } else {
        None
    };
    Ok(CompiledXmlSchema {
        kind: XmlSchemaKind::W3cXsd,
        expected_root,
        simple_types: st.simple_types,
        elements: st.elements,
    })
}

/// Compiles an XML 1.0 `DTD` (`<!DOCTYPE ...>`, `<!ELEMENT ...>`, `<!ATTLIST ...>`) into a [`CompiledXmlSchema`].
///
/// # Arguments
///
/// * `dtd` - Trimmed `UTF-8` DTD or `<!DOCTYPE ...>` declaration text.
/// * `schema_label` - Display path or identifier for error messages.
///
/// # Errors
///
/// Returns [`CoblangError::XmlSchemaValidation`] on unterminated `<!...` markup or empty DTD content.
fn compile_dtd_schema(dtd: &str, schema_label: &str) -> Result<CompiledXmlSchema> {
    let mut elements: BTreeMap<String, XmlElementRule> = BTreeMap::new();
    let mut expected_root: Option<String> = None;
    let mut rest = dtd;

    if let Some(after_dt) = rest.strip_prefix("<!DOCTYPE") {
        let trimmed = after_dt.trim_start();
        let root_end = trimmed
            .find(|c: char| c.is_ascii_whitespace() || c == '[' || c == '>')
            .unwrap_or(trimmed.len());
        let root = trimmed.get(..root_end).unwrap_or("").trim();
        if !root.is_empty() {
            expected_root = Some(String::from(root));
        }
        if let Some(open_br) = trimmed.find('[')
            && let Some(close_br) = trimmed.rfind(']')
            && open_br < close_br
        {
            rest = trimmed.get(open_br + 1..close_br).unwrap_or("");
        }
    }

    let mut cursor = rest;
    while let Some(pos) = cursor.find("<!") {
        let after = cursor.get(pos + 2..).unwrap_or("");
        let Some(end_gt) = after.find('>') else {
            return Err(CoblangError::XmlSchemaValidation {
                schema_label: String::from(schema_label),
                line: coblang_common::LineNumber::ONE,
                reason: String::from("unterminated DTD declaration missing `>`"),
            });
        };
        let decl = after.get(..end_gt).unwrap_or("").trim();
        if let Some(body) = decl.strip_prefix("ELEMENT") {
            parse_dtd_element_decl(body.trim(), &mut elements);
        } else if let Some(body) = decl.strip_prefix("ATTLIST") {
            parse_dtd_attlist_decl(body.trim(), &mut elements);
        }
        cursor = after.get(end_gt + 1..).unwrap_or("");
    }

    if elements.is_empty() && expected_root.is_none() {
        return Err(CoblangError::XmlSchemaValidation {
            schema_label: String::from(schema_label),
            line: coblang_common::LineNumber::ONE,
            reason: String::from("DTD contains no <!ELEMENT> or <!DOCTYPE> declarations"),
        });
    }
    Ok(CompiledXmlSchema {
        kind: XmlSchemaKind::XmlDtd,
        expected_root,
        simple_types: BTreeMap::new(),
        elements,
    })
}

/// Parses the body of `<!ELEMENT name spec>` into `elements`.
///
/// # Arguments
///
/// * `body` - Trimmed text following `<!ELEMENT`.
/// * `elements` - Mutable map of compiled [`XmlElementRule`] definitions.
fn parse_dtd_element_decl(body: &str, elements: &mut BTreeMap<String, XmlElementRule>) {
    let mut parts = body.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").trim();
    let spec = parts.next().unwrap_or("").trim();
    if name.is_empty() {
        return;
    }
    let rule = elements
        .entry(String::from(name))
        .or_insert_with(|| XmlElementRule {
            name: String::from(name),
            reject_undeclared_attrs: false,
            ..XmlElementRule::default()
        });
    if spec == "EMPTY" || spec == "(#PCDATA)" {
        rule.compositor = XmlCompositorKind::EmptyLeaf;
    } else if spec == "ANY" {
        rule.compositor = XmlCompositorKind::Any;
    } else if let Some(inner) = spec.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        let is_choice = inner.contains('|');
        rule.compositor = if is_choice {
            XmlCompositorKind::Choice
        } else {
            XmlCompositorKind::Sequence
        };
        let sep = if is_choice { '|' } else { ',' };
        for raw_tok in inner.split(sep) {
            let tok = raw_tok.trim();
            if tok.is_empty() || tok == "#PCDATA" {
                continue;
            }
            let (cname, min_o, max_o) = tok
                .strip_suffix('?')
                .map(|stem| (stem.trim(), 0, Some(1)))
                .or_else(|| tok.strip_suffix('*').map(|stem| (stem.trim(), 0, None)))
                .or_else(|| tok.strip_suffix('+').map(|stem| (stem.trim(), 1, None)))
                .unwrap_or((tok, 1, Some(1)));
            rule.children.push(XmlChildParticle {
                name: String::from(cname),
                min_occurs: min_o,
                max_occurs: max_o,
            });
        }
    }
}

/// Parses the body of `<!ATTLIST elem attr type default ...>` into `elements`.
///
/// # Arguments
///
/// * `body` - Trimmed text following `<!ATTLIST`.
/// * `elements` - Mutable map of compiled [`XmlElementRule`] definitions.
fn parse_dtd_attlist_decl(body: &str, elements: &mut BTreeMap<String, XmlElementRule>) {
    let tokens: Vec<&str> = body.split_whitespace().collect();
    let Some(&elem_name) = tokens.first() else {
        return;
    };
    let rule = elements
        .entry(String::from(elem_name))
        .or_insert_with(|| XmlElementRule {
            name: String::from(elem_name),
            compositor: XmlCompositorKind::Any,
            reject_undeclared_attrs: true,
            ..XmlElementRule::default()
        });
    rule.reject_undeclared_attrs = true;
    let mut idx = 1_usize;
    while let (Some(&aname), Some(&atype), Some(&adef)) =
        (tokens.get(idx), tokens.get(idx + 1), tokens.get(idx + 2))
    {
        let usage = if adef == "#REQUIRED" {
            XmlAttributeUse::Required
        } else {
            XmlAttributeUse::Optional
        };
        let mut vtype = XmlSimpleTypeRule::default();
        if let Some(enums) = atype.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            vtype.enumerations = enums.split('|').map(|s| String::from(s.trim())).collect();
        }
        rule.attributes.insert(
            String::from(aname),
            XmlAttributeRule {
                name: String::from(aname),
                usage,
                value_type: vtype,
            },
        );
        idx += 3;
    }
}

/// Strips any `prefix:` namespace qualifier from an XML `QName`.
///
/// # Arguments
///
/// * `qname` - Qualified or local XML identifier.
#[must_use]
fn strip_xml_prefix(qname: &str) -> &str {
    qname.split_once(':').map_or(qname, |(_, local)| local)
}

/// Parses an optional-sign base-10 integer string into `i64`.
///
/// # Arguments
///
/// * `s` - Candidate integer text.
#[must_use]
fn parse_xml_integer(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    s.parse::<i64>().ok()
}

/// Returns `true` when `s` conforms to W3C `xs:decimal` lexical representation (`[+-]?digits(\.digits)?`).
///
/// # Arguments
///
/// * `s` - Candidate decimal text.
#[must_use]
fn is_valid_xml_decimal(s: &str) -> bool {
    let body = s
        .strip_prefix('+')
        .or_else(|| s.strip_prefix('-'))
        .unwrap_or(s);
    if body.is_empty() {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for b in body.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return false;
        }
    }
    saw_digit
}

/// Returns `true` when `s` conforms to `YYYY-MM-DD` (`xs:date`).
///
/// # Arguments
///
/// * `s` - Candidate ISO-8601 date text.
#[must_use]
fn is_valid_iso_date(s: &str) -> bool {
    let mut parts = s.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return false;
    }
    let (Ok(_yv), Ok(mv), Ok(dv)) = (y.parse::<u16>(), m.parse::<u8>(), d.parse::<u8>()) else {
        return false;
    };
    (1..=12).contains(&mv) && (1..=31).contains(&dv)
}
