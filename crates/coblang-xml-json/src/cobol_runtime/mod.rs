//! COBOL runtime dialect adapters for `XML GENERATE`, `JSON GENERATE`, and streaming push-mode `XML PARSE` (`Milestone M20`).

/// Submodule `generators` of `cobol_runtime`.
mod generators;
/// Submodule `xml_stream_parser` of `cobol_runtime`.
mod xml_stream_parser;

use crate::types::{JsonCode, NameOverride, SuppressCategoryFilter, XmlCode, XmlNodePlacement};
use crate::xml_gen::XmlAttributeMode;
use crate::xml_validate::XmlSchemaValidator;
use std::collections::{BTreeMap, VecDeque};

pub use self::generators::{cobol_json_generate_into_buffer, cobol_xml_generate_into_buffer};

/// ASCII horizontal tab (`0x09`).
const CH_TAB: char = 0x09_u8 as char;

/// ASCII line-feed (`0x0A`).
const CH_LF: char = 0x0A_u8 as char;

/// ASCII carriage-return (`0x0D`).
const CH_CR: char = 0x0D_u8 as char;

/// ASCII double-quote (`0x22`).
const CH_DQUOTE: char = 0x22_u8 as char;

/// ASCII single-quote (`0x27`).
const CH_SQUOTE: char = 0x27_u8 as char;

/// Maximum buffered `CONTENT-CHARACTERS` byte count before a streaming split (`XML-INFORMATION = 2`).
const STREAM_TEXT_SPLIT_THRESHOLD: usize = 300;

/// Recoverable `XML-CODE` for an undeclared attribute namespace prefix (`201`).
pub const XML_CODE_UNDECLARED_ATTR_NS: i32 = 264_192;

/// Recoverable `XML-CODE` for an undeclared element namespace prefix (`201`).
pub const XML_CODE_UNDECLARED_ELEM_NS: i32 = 264_193;

/// Non-recoverable `XML-CODE` for malformed XML markup (`68`).
pub const XML_CODE_FATAL_SYNTAX: i32 = 786_432;

/// `XML GENERATE` exception code for invalid `NAMESPACE` URI characters (`416`).
pub const XML_GEN_CODE_INVALID_NAMESPACE: i32 = 416;

/// `XML GENERATE` exception code when invalid XML bytes were hex-encoded (`417`).
pub const XML_GEN_CODE_HEX_ENCODED: i32 = 417;

/// `XML GENERATE` exception code for invalid `NAMESPACE-PREFIX` (`419`).
pub const XML_GEN_CODE_INVALID_PREFIX: i32 = 419;

/// Controls space trimming direction on alphanumeric COBOL items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JustifiedTrim {
    /// Standard left-justified item (trims trailing spaces).
    Standard,
    /// `JUSTIFIED RIGHT` item (trims leading spaces).
    Right,
}

/// Decimal point character emitted for numeric items (`DPC-IN-DATA`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecimalSepMode {
    /// Standard ASCII period (`'.'`).
    Period,
    /// European decimal comma (`','`).
    Comma,
}

/// `WITH XML-DECLARATION` emission mode for COBOL `XML GENERATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CobolXmlDeclMode {
    /// Do not prepend an XML declaration.
    Omit,
    /// Prepend XML 1.0 version header followed by LF.
    IncludeLf,
}

/// Elementary COBOL data classification for `XML GENERATE` / `JSON GENERATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CobolGenCategory {
    /// Alphanumeric, alphabetic, or alphanumeric-edited item.
    Alphanumeric(JustifiedTrim),
    /// Exact numeric or index item.
    Numeric,
    /// Numeric-edited item (unquoted in XML, quoted string in JSON).
    NumericEdited,
    /// Boolean mapped item (`"true"` or `"false"` in JSON).
    Boolean,
}

/// Node payload inside a [`CobolGenNode`] hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CobolGenNodeKind {
    /// Leaf scalar item with decoded text and raw underlying storage bytes.
    Elementary {
        /// COBOL category.
        category: CobolGenCategory,
        /// Pre-formatted canonical string (using `.` decimal point for numbers).
        formatted: String,
        /// Raw underlying COBOL storage bytes (used for figurative `SUPPRESS` and hex fallback).
        raw_bytes: Vec<u8>,
    },
    /// Group item with ordered subordinate fields.
    Group {
        /// Subordinate items in declaration order.
        children: Vec<CobolGenNode>,
    },
    /// `OCCURS` table with `0..=N` active occurrences.
    Table {
        /// Active element nodes.
        occurrences: Vec<CobolGenNode>,
    },
}

/// Field-ID-addressed COBOL data node for `XML GENERATE` and `JSON GENERATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CobolGenNode {
    /// Unique `DataItemId` (`u32`) for matching `NAME OF`, `TYPE OF`, and `SUPPRESS`.
    pub field_id: u32,
    /// Original source-cased COBOL identifier (`"FILLER"` when unnamed).
    pub raw_name: String,
    /// Elementary, group, or table payload.
    pub kind: CobolGenNodeKind,
}

/// Bitmask of `WHEN` figurative conditions in a COBOL `SUPPRESS` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CobolSuppressMask(u8);

/// Node placement filter on `SUPPRESS EVERY ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuppressPlacementFilter {
    /// Matches elements, attributes, and content.
    Any,
    /// Matches `ELEMENT` nodes only.
    ElementOnly,
    /// Matches `ATTRIBUTE` nodes only.
    AttributeOnly,
    /// Matches `CONTENT` nodes only.
    ContentOnly,
}

/// Generic `SUPPRESS EVERY ...` rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CobolGenericSuppress {
    /// Category filter (`Any`, `NumericOnly`, `NonNumericOnly`).
    pub category: SuppressCategoryFilter,
    /// XML placement filter.
    pub placement: SuppressPlacementFilter,
    /// Figurative condition mask.
    pub mask: CobolSuppressMask,
}

/// Options governing COBOL `XML GENERATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CobolXmlGenOptions {
    /// XML declaration header mode.
    pub xml_decl: CobolXmlDeclMode,
    /// Default attribute vs child-element mode.
    pub attr_mode: XmlAttributeMode,
    /// Decimal separator mode (`DPC-IN-DATA`).
    pub decimal_sep: DecimalSepMode,
    /// Raw `NAMESPACE` operand bytes (if clause specified).
    pub namespace_raw: Option<Vec<u8>>,
    /// Raw `NAMESPACE-PREFIX` operand bytes (if clause specified).
    pub namespace_prefix_raw: Option<Vec<u8>>,
    /// Field-ID-keyed `NAME OF` overrides.
    pub name_overrides: BTreeMap<u32, NameOverride>,
    /// Field-ID-keyed `TYPE OF` overrides.
    pub type_overrides: BTreeMap<u32, XmlNodePlacement>,
    /// Field-ID-keyed `SUPPRESS <field>` overrides (later rule for same field wins).
    pub field_suppress: BTreeMap<u32, CobolSuppressMask>,
    /// Generic `SUPPRESS EVERY ...` rules.
    pub generic_suppress: Vec<CobolGenericSuppress>,
}

/// Outcome of [`cobol_xml_generate_into_buffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CobolXmlGenResult {
    /// Resulting `XML-CODE` (`0` on success, `400`/`416`/`417`/`419` on exception).
    pub xml_code: XmlCode,
    /// Full generated character/byte count for `COUNT IN`.
    pub full_count: usize,
}

/// Shared XML namespace & hex-fallback context passed during tree traversal.
struct XmlEmitCtx<'a> {
    /// Generation options.
    opts: &'a CobolXmlGenOptions,
    /// Active namespace URI.
    ns_uri: Option<&'a str>,
    /// Active namespace prefix.
    ns_pfx: Option<&'a str>,
    /// Set to `true` when invalid XML bytes are hex-encoded (`417`).
    had_hex: bool,
}

/// Root vs child element position flag in XML emission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeDepth {
    /// Outermost root node.
    Root,
    /// Nested child node.
    Child,
}

/// Encoded XML scalar payload distinguishing valid character data from non-XML raw hex bytes.
enum FormattedXmlScalar {
    /// Valid XML character text ready for escaping.
    Text(String),
    /// Lowercase hex byte string emitted inside `<hex.tag>` when raw bytes are invalid XML/UTF-8.
    InvalidHex(String),
}

/// Options governing COBOL `JSON GENERATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CobolJsonGenOptions {
    /// Decimal separator mode (`DPC-IN-DATA`).
    pub decimal_sep: DecimalSepMode,
    /// Field-ID-keyed `NAME OF` overrides.
    pub name_overrides: BTreeMap<u32, NameOverride>,
    /// Field-ID-keyed `SUPPRESS <field>` overrides.
    pub field_suppress: BTreeMap<u32, CobolSuppressMask>,
    /// Generic `SUPPRESS EVERY ...` rules.
    pub generic_suppress: Vec<CobolGenericSuppress>,
}

/// Outcome of [`cobol_json_generate_into_buffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CobolJsonGenResult {
    /// Resulting `JSON-CODE` (`0` on success, `1` on buffer overflow).
    pub json_code: JsonCode,
    /// Full generated character/byte count for `COUNT IN`.
    pub full_count: usize,
}

/// `XML PARSE` streaming compatibility mode (`XMLSS` vs `COMPAT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CobolXmlStreamMode {
    /// Modern XML System Services mode (emits `END-OF-INPUT` & `NAMESPACE-DECLARATION`).
    Xmlss,
    /// Legacy compatibility mode (`-fno-xml-parse-xmlss`).
    Compat,
}

/// End-of-stream confirmation flag inside [`CobolXmlStreamParser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EofState {
    /// Current segment reached end, but handler may feed another segment (`XML-CODE = 1`).
    SegmentBoundary,
    /// Final end of input confirmed (`XML-CODE == 0` after `END-OF-INPUT` or `Compat` mode).
    Confirmed,
}

/// Single event yielded by [`CobolXmlStreamParser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CobolXmlStreamEvent {
    /// `XML-EVENT` register string (`<= 30` ASCII bytes).
    pub event_name: &'static str,
    /// Initial `XML-CODE` for this event (`0`, `264192`, `264193`, `786432`).
    pub xml_code: i32,
    /// `XML-INFORMATION` value (`0`, `1` complete content, `2` split content).
    pub xml_information: i32,
    /// `XML-TEXT` dynamic payload.
    pub xml_text: String,
    /// `XML-NAMESPACE` dynamic URI.
    pub xml_namespace: String,
    /// `XML-NAMESPACE-PREFIX` dynamic prefix.
    pub xml_namespace_prefix: String,
    /// Optional `libcob: ...: warning: ...` diagnostic to emit on stderr before invoking handler.
    pub stderr_warning: Option<String>,
}

/// Post-handler continuation action returned by [`CobolXmlStreamParser::after_handler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CobolXmlPostAction {
    /// Parsing has finished or aborted.
    Finished,
    /// Continue polling next event from current buffer.
    Continue,
    /// Handler set `XML-CODE = 1` on `END-OF-INPUT`; caller should feed next segment.
    NeedMoreInput,
}

/// Paired `<tag>` vs self-closing `<tag/>` classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TagClosing {
    /// `<tag>...</tag>`.
    Paired,
    /// `<tag/>`.
    SelfClosing,
}

/// Resolved opening-tag header passed to `emit_open_tag_events`.
struct OpenElemHead<'a> {
    /// Element local name.
    local: &'a str,
    /// Element namespace prefix.
    prefix: &'a str,
    /// Resolved element namespace URI.
    ns: &'a str,
    /// Self-closing vs paired tag.
    closing: TagClosing,
    /// Saved `ns_bindings` length prior to this tag.
    saved_ns_len: usize,
}

/// Pending handler-feedback state inside [`CobolXmlStreamParser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AwaitKind {
    /// Normal event delivery.
    Normal,
    /// Waiting for `XML-CODE` (`0` vs `1`) after `END-OF-INPUT`.
    EndOfInput,
    /// Waiting for `XML-CODE` (`0` recovery vs abort) after recoverable `EXCEPTION`.
    RecoverableException,
}

/// Compact bitmask of lifecycle flags inside [`CobolXmlStreamParser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct StreamFlags(u8);

/// Streaming push-mode XML 1.0 + Namespaces parser for COBOL `XML PARSE`.
#[derive(Debug, Clone)]
pub struct CobolXmlStreamParser {
    /// Source file display name for runtime warnings.
    source_file: String,
    /// 1-based source line of `XML PARSE` statement.
    source_line: u32,
    /// `XMLSS` vs `COMPAT` mode.
    mode: CobolXmlStreamMode,
    /// Unconsumed UTF-8 input accumulator across segments.
    buf: String,
    /// Pending events ready for delivery.
    queue: VecDeque<CobolXmlStreamEvent>,
    /// Open element stack `(local_name, prefix, ns_uri, scope_depth)`.
    elem_stack: Vec<(String, String, String, usize)>,
    /// Active `(prefix, uri)` bindings.
    ns_bindings: Vec<(String, String)>,
    /// Accumulated `CONTENT-CHARACTERS` text inside an element.
    text_accum: String,
    /// Pending handler-feedback state.
    await_kind: AwaitKind,
    /// Lifecycle flags.
    flags: StreamFlags,
    /// Optional streaming W3C XSD or XML DTD validator (`VALIDATING WITH`).
    validator: Option<XmlSchemaValidator>,
}

/// List of `(name, value)` XML attribute pairs.
type AttrPairList = Vec<(String, String)>;
