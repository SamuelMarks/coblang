//! Cohesive `generators` submodule for `cobol_runtime`.

use super::{
    CH_CR, CH_DQUOTE, CH_LF, CH_TAB, CobolGenCategory, CobolGenNode, CobolGenNodeKind,
    CobolGenericSuppress, CobolJsonGenOptions, CobolJsonGenResult, CobolSuppressMask,
    CobolXmlDeclMode, CobolXmlGenOptions, CobolXmlGenResult, DecimalSepMode, FormattedXmlScalar,
    JustifiedTrim, NodeDepth, StreamFlags, SuppressPlacementFilter, XML_GEN_CODE_HEX_ENCODED,
    XML_GEN_CODE_INVALID_NAMESPACE, XML_GEN_CODE_INVALID_PREFIX, XmlEmitCtx,
};
use crate::json_gen::escape_json_string_into;
use crate::types::{
    JsonCode, NameOverride, SuppressCategoryFilter, XmlCode, XmlNodePlacement, is_zero_numeric_str,
};
use crate::xml_gen::{XmlAttributeMode, is_valid_xml_ncname};
use crate::xml_parse::{is_valid_xml_char, is_xml_name_char, is_xml_name_start};
use std::collections::BTreeMap;
use std::fmt::Write as _;

impl CobolSuppressMask {
    /// Unconditional suppression (`SUPPRESS field` without `WHEN`).
    pub const UNCONDITIONAL: Self = Self(0);
    /// `WHEN ZERO` / `ZEROS` / `ZEROES`.
    pub const ZERO: u8 = 1 << 0;
    /// `WHEN SPACE` / `SPACES`.
    pub const SPACE: u8 = 1 << 1;
    /// `WHEN LOW-VALUE` / `LOW-VALUES`.
    pub const LOW_VALUE: u8 = 1 << 2;
    /// `WHEN HIGH-VALUE` / `HIGH-VALUES`.
    pub const HIGH_VALUE: u8 = 1 << 3;

    /// Constructs a mask from raw condition bits (`0` = unconditional).
    ///
    /// # Arguments
    /// * `bits` - Bitwise OR of `ZERO`, `SPACE`, `LOW_VALUE`, `HIGH_VALUE`, or `0`.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// Returns the raw bit representation.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Evaluates whether an elementary item matches this suppression mask.
    ///
    /// # Arguments
    /// * `category` - Elementary item category.
    /// * `formatted` - Canonical `.`-formatted value string.
    /// * `raw_bytes` - Underlying COBOL storage bytes.
    #[must_use]
    pub fn matches_elementary(
        self,
        category: CobolGenCategory,
        formatted: &str,
        raw_bytes: &[u8],
    ) -> bool {
        if self.0 == 0 {
            return true;
        }
        if (self.0 & Self::ZERO) != 0 {
            let is_z = match category {
                CobolGenCategory::Numeric => is_zero_numeric_str(formatted),
                CobolGenCategory::Alphanumeric(_)
                | CobolGenCategory::NumericEdited
                | CobolGenCategory::Boolean => {
                    !raw_bytes.is_empty() && raw_bytes.iter().all(|&b| b == b'0')
                }
            };
            if is_z {
                return true;
            }
        }
        if (self.0 & Self::SPACE) != 0
            && !raw_bytes.is_empty()
            && raw_bytes.iter().all(|&b| b == b' ')
        {
            return true;
        }
        if (self.0 & Self::LOW_VALUE) != 0
            && !raw_bytes.is_empty()
            && raw_bytes.iter().all(|&b| b == 0x00)
        {
            return true;
        }
        (self.0 & Self::HIGH_VALUE) != 0
            && !raw_bytes.is_empty()
            && raw_bytes.iter().all(|&b| b == 0xFF)
    }
}

impl SuppressPlacementFilter {
    /// Checks whether `placement` satisfies this filter.
    ///
    /// # Arguments
    /// * `placement` - Effective [`XmlNodePlacement`].
    #[must_use]
    pub const fn matches(self, placement: XmlNodePlacement) -> bool {
        match self {
            Self::Any => true,
            Self::ElementOnly => matches!(placement, XmlNodePlacement::Element),
            Self::AttributeOnly => matches!(placement, XmlNodePlacement::Attribute),
            Self::ContentOnly => matches!(placement, XmlNodePlacement::Content),
        }
    }
}

impl Default for CobolXmlGenOptions {
    /// Returns default `XML GENERATE` options (`Omit` declaration, `ElementsOnly`, `Period`).
    fn default() -> Self {
        Self {
            xml_decl: CobolXmlDeclMode::Omit,
            attr_mode: XmlAttributeMode::ElementsOnly,
            decimal_sep: DecimalSepMode::Period,
            namespace_raw: None,
            namespace_prefix_raw: None,
            name_overrides: BTreeMap::new(),
            type_overrides: BTreeMap::new(),
            field_suppress: BTreeMap::new(),
            generic_suppress: Vec::new(),
        }
    }
}

/// Generates COBOL XML into `dest`, returning `(XML-CODE, full_count)`.
///
/// # Arguments
/// * `root` - Root [`CobolGenNode`] hierarchy.
/// * `opts` - [`CobolXmlGenOptions`] configuration.
/// * `dest` - Destination COBOL receiving buffer.
pub fn cobol_xml_generate_into_buffer(
    root: &CobolGenNode,
    opts: &CobolXmlGenOptions,
    dest: &mut [u8],
) -> CobolXmlGenResult {
    let ns_uri = match validate_namespace_uri(opts.namespace_raw.as_deref()) {
        Ok(v) => v,
        Err(code) => {
            return CobolXmlGenResult {
                xml_code: code,
                full_count: 0,
            };
        }
    };
    let ns_pfx =
        match validate_namespace_prefix(opts.namespace_prefix_raw.as_deref(), ns_uri.as_deref()) {
            Ok(v) => v,
            Err(code) => {
                return CobolXmlGenResult {
                    xml_code: code,
                    full_count: 0,
                };
            }
        };

    let mut out = String::new();
    if opts.xml_decl == CobolXmlDeclMode::IncludeLf {
        let _ignored = write!(out, "<?xml version={CH_DQUOTE}1.0{CH_DQUOTE}?>{CH_LF}");
    }
    let mut ctx = XmlEmitCtx {
        opts,
        ns_uri: ns_uri.as_deref(),
        ns_pfx: ns_pfx.as_deref(),
        had_hex: false,
    };
    emit_xml_node(root, &mut ctx, NodeDepth::Root, &mut out);

    let full_count = out.len();
    let payload = out.as_bytes();
    if full_count <= dest.len() {
        for (d, &s) in dest.iter_mut().zip(payload.iter()) {
            *d = s;
        }
        for d in dest.iter_mut().skip(full_count) {
            *d = b' ';
        }
        let xml_code = if ctx.had_hex {
            XmlCode::new(XML_GEN_CODE_HEX_ENCODED)
        } else {
            XmlCode::ZERO
        };
        CobolXmlGenResult {
            xml_code,
            full_count,
        }
    } else {
        for (d, &s) in dest.iter_mut().zip(payload.iter()) {
            *d = s;
        }
        CobolXmlGenResult {
            xml_code: XmlCode::BUFFER_OVERFLOW,
            full_count: full_count.saturating_add(1),
        }
    }
}

/// Validates optional `NAMESPACE` bytes, returning trimmed URI or `Err(XmlCode(416))`.
///
/// # Arguments
/// * `raw` - Optional raw COBOL bytes of the `NAMESPACE` expression.
///
/// # Errors
///
/// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
pub(super) fn validate_namespace_uri(raw: Option<&[u8]>) -> Result<Option<String>, XmlCode> {
    let Some(bytes) = raw else {
        return Ok(None);
    };
    let Ok(s) = std::str::from_utf8(bytes) else {
        return Err(XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE));
    };
    let trimmed = s.trim_end_matches(' ');
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed
        .chars()
        .any(|c| c <= ' ' || !is_valid_xml_char(c) || c == '<' || c == '>' || c == CH_DQUOTE)
    {
        return Err(XmlCode::new(XML_GEN_CODE_INVALID_NAMESPACE));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Validates optional `NAMESPACE-PREFIX` bytes, returning trimmed prefix or `Err(XmlCode(419))`.
///
/// # Arguments
/// * `raw` - Optional raw COBOL bytes of the `NAMESPACE-PREFIX` expression.
/// * `ns_uri` - Active `NAMESPACE` URI if present.
///
/// # Errors
///
/// Returns `Err(XmlCode)` when validation, decoding, or execution fails.
pub(super) fn validate_namespace_prefix(
    raw: Option<&[u8]>,
    ns_uri: Option<&str>,
) -> Result<Option<String>, XmlCode> {
    let Some(bytes) = raw else {
        return Ok(None);
    };
    let Ok(s) = std::str::from_utf8(bytes) else {
        return Err(XmlCode::new(XML_GEN_CODE_INVALID_PREFIX));
    };
    let trimmed = s.trim_end_matches(' ');
    if trimmed.is_empty() {
        return Ok(None);
    }
    if ns_uri.is_none() || !is_valid_xml_ncname(trimmed) || trimmed == "xml" || trimmed == "xmlns" {
        return Err(XmlCode::new(XML_GEN_CODE_INVALID_PREFIX));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Resolves sanitized XML tag name (`None` when `FILLER` or `NAME IS OMITTED`).
///
/// # Arguments
/// * `node` - Target [`CobolGenNode`].
/// * `overrides` - Field-ID name overrides.
pub(super) fn resolve_xml_tag_name(
    node: &CobolGenNode,
    overrides: &BTreeMap<u32, NameOverride>,
) -> Option<String> {
    let base = match overrides.get(&node.field_id) {
        Some(NameOverride::Omitted) => return None,
        Some(NameOverride::Rename(s)) => s.as_str(),
        None => {
            if node.raw_name.eq_ignore_ascii_case("FILLER") || node.raw_name.is_empty() {
                return None;
            }
            node.raw_name.as_str()
        }
    };
    Some(sanitize_xml_tag(base))
}

/// Prepends `'_'` if `name` starts with an invalid XML `NCName` start char (such as `'0'..='9'`).
///
/// # Arguments
/// * `name` - Candidate tag or attribute name.
pub(super) fn sanitize_xml_tag(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 1);
    if let Some(first) = name.chars().next()
        && !is_xml_name_start(first)
    {
        out.push('_');
    }
    for ch in name.chars() {
        if is_xml_name_char(ch) && ch != ':' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

/// Checks whether an elementary item should be suppressed under `XML GENERATE` or `JSON GENERATE`.
///
/// # Arguments
/// * `field_id` - Item `DataItemId` (`u32`).
/// * `category` - Item category.
/// * `placement` - Effective XML node placement.
/// * `formatted` - Canonical `.`-formatted value string.
/// * `raw_bytes` - Raw COBOL storage bytes.
/// * `field_suppress` - Field-specific rules.
/// * `generic_suppress` - Generic `EVERY` rules.
pub(super) fn should_suppress_cobol_leaf(
    field_id: u32,
    category: CobolGenCategory,
    placement: XmlNodePlacement,
    formatted: &str,
    raw_bytes: &[u8],
    field_suppress: &BTreeMap<u32, CobolSuppressMask>,
    generic_suppress: &[CobolGenericSuppress],
) -> bool {
    if let Some(&mask) = field_suppress.get(&field_id) {
        return mask.matches_elementary(category, formatted, raw_bytes);
    }
    let is_num = matches!(category, CobolGenCategory::Numeric);
    generic_suppress.iter().any(|rule| {
        let cat_ok = match rule.category {
            SuppressCategoryFilter::Any => true,
            SuppressCategoryFilter::NumericOnly => is_num,
            SuppressCategoryFilter::NonNumericOnly => !is_num,
        };
        cat_ok
            && rule.placement.matches(placement)
            && rule.mask.matches_elementary(category, formatted, raw_bytes)
    })
}

/// Formats an elementary item's text for XML output, returning [`FormattedXmlScalar::InvalidHex`] on invalid XML bytes.
///
/// # Arguments
/// * `category` - Elementary category.
/// * `formatted` - Canonical formatted value.
/// * `raw_bytes` - Raw storage bytes.
/// * `decimal_sep` - Decimal separator policy.
pub(super) fn format_xml_scalar(
    category: CobolGenCategory,
    formatted: &str,
    raw_bytes: &[u8],
    decimal_sep: DecimalSepMode,
) -> FormattedXmlScalar {
    match category {
        CobolGenCategory::Alphanumeric(just) => {
            let Ok(utf8) = std::str::from_utf8(raw_bytes) else {
                return FormattedXmlScalar::InvalidHex(hex_lower(raw_bytes));
            };
            if utf8.chars().any(|c| !is_valid_xml_char(c)) {
                return FormattedXmlScalar::InvalidHex(hex_lower(raw_bytes));
            }
            FormattedXmlScalar::Text(trim_cobol_alpha(utf8, just))
        }
        CobolGenCategory::Numeric => {
            if decimal_sep == DecimalSepMode::Comma {
                FormattedXmlScalar::Text(formatted.replace('.', ","))
            } else {
                FormattedXmlScalar::Text(formatted.to_owned())
            }
        }
        CobolGenCategory::NumericEdited | CobolGenCategory::Boolean => {
            FormattedXmlScalar::Text(formatted.to_owned())
        }
    }
}

/// Trims COBOL alphanumeric string preserving a single `' '` when a non-empty field is all spaces.
///
/// # Arguments
/// * `s` - Raw UTF-8 string slice.
/// * `just` - Justification trimming direction.
pub(super) fn trim_cobol_alpha(s: &str, just: JustifiedTrim) -> String {
    if s.is_empty() {
        return String::new();
    }
    let trimmed = match just {
        JustifiedTrim::Standard => s.trim_end_matches(' '),
        JustifiedTrim::Right => s.trim_start_matches(' '),
    };
    if trimmed.is_empty() {
        String::from(" ")
    } else {
        trimmed.to_owned()
    }
}

/// Encodes `bytes` as lowercase ASCII hexadecimal.
///
/// # Arguments
/// * `bytes` - Raw byte slice.
pub(super) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ignored = write!(out, "{b:02x}");
    }
    out
}

/// Appends XML-escaped character data (`&`, `<`, `>`).
///
/// # Arguments
/// * `text` - Unescaped string.
/// * `out` - Destination buffer.
pub(super) fn push_xml_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

/// Appends XML-escaped attribute value (`&`, `<`, `>`, double-quote, tab, CR, LF).
///
/// # Arguments
/// * `text` - Unescaped attribute value.
/// * `out` - Destination buffer.
pub(super) fn push_xml_attr(text: &str, out: &mut String) {
    for ch in text.chars() {
        if ch == '&' {
            out.push_str("&amp;");
        } else if ch == '<' {
            out.push_str("&lt;");
        } else if ch == '>' {
            out.push_str("&gt;");
        } else if ch == CH_DQUOTE {
            out.push_str("&quot;");
        } else if ch == CH_TAB {
            out.push_str("&#9;");
        } else if ch == CH_LF {
            out.push_str("&#10;");
        } else if ch == CH_CR {
            out.push_str("&#13;");
        } else {
            out.push(ch);
        }
    }
}

/// Emits a single [`CobolGenNode`] into `out`, returning `true` if anything was written.
///
/// # Arguments
/// * `node` - Current node.
/// * `ctx` - Mutable XML emission context.
/// * `depth` - `Root` vs `Child`.
/// * `out` - Output XML accumulator.
pub(super) fn emit_xml_node(
    node: &CobolGenNode,
    ctx: &mut XmlEmitCtx<'_>,
    depth: NodeDepth,
    out: &mut String,
) -> bool {
    let is_root = depth == NodeDepth::Root;
    if !is_root
        && let Some(&mask) = ctx.opts.field_suppress.get(&node.field_id)
        && mask.bits() == 0
    {
        return false;
    }
    match &node.kind {
        CobolGenNodeKind::Table { occurrences } => {
            let mut any = false;
            for occ in occurrences {
                if emit_xml_node(occ, ctx, NodeDepth::Child, out) {
                    any = true;
                }
            }
            any
        }
        CobolGenNodeKind::Elementary {
            category,
            formatted,
            raw_bytes,
        } => {
            let Some(local_tag) = resolve_xml_tag_name(node, &ctx.opts.name_overrides) else {
                return false;
            };
            if should_suppress_cobol_leaf(
                node.field_id,
                *category,
                XmlNodePlacement::Element,
                formatted,
                raw_bytes,
                &ctx.opts.field_suppress,
                &ctx.opts.generic_suppress,
            ) {
                return false;
            }
            let qname = qualify_tag(ctx.ns_pfx, &local_tag);
            let xmlns_decl = root_xmlns_attr(depth, ctx.ns_uri, ctx.ns_pfx);
            match format_xml_scalar(*category, formatted, raw_bytes, ctx.opts.decimal_sep) {
                FormattedXmlScalar::Text(val) => {
                    if val.is_empty() {
                        let _ignored = write!(out, "<{qname}{xmlns_decl}/>");
                    } else {
                        let _ignored = write!(out, "<{qname}{xmlns_decl}>");
                        push_xml_text(&val, out);
                        let _ignored = write!(out, "</{qname}>");
                    }
                }
                FormattedXmlScalar::InvalidHex(hex_str) => {
                    ctx.had_hex = true;
                    let _ignored = write!(out, "<hex.{qname}{xmlns_decl}>{hex_str}</hex.{qname}>");
                }
            }
            true
        }
        CobolGenNodeKind::Group { children } => emit_xml_group(node, children, ctx, depth, out),
    }
}

/// Emits a `Group` [`CobolGenNode`] into `out`, returning `true` if anything was written.
///
/// # Arguments
/// * `node` - Group node.
/// * `children` - Subordinate child nodes.
/// * `ctx` - Mutable XML emission context.
/// * `depth` - `Root` vs `Child`.
/// * `out` - Destination string buffer.
pub(super) fn emit_xml_group(
    node: &CobolGenNode,
    children: &[CobolGenNode],
    ctx: &mut XmlEmitCtx<'_>,
    depth: NodeDepth,
    out: &mut String,
) -> bool {
    let is_root = depth == NodeDepth::Root;
    let tag_opt = resolve_xml_tag_name(node, &ctx.opts.name_overrides);
    if !is_root && tag_opt.is_none() {
        let mut any = false;
        for ch in children {
            if emit_xml_node(ch, ctx, NodeDepth::Child, out) {
                any = true;
            }
        }
        return any;
    }
    let mut attr_buf = root_xmlns_attr(depth, ctx.ns_uri, ctx.ns_pfx);
    let mut body_buf = String::new();
    let mut emitted_child = false;
    for ch in children {
        if emit_xml_group_child(ch, ctx, &mut attr_buf, &mut body_buf) {
            emitted_child = true;
        }
    }
    if !is_root && !emitted_child {
        return false;
    }
    if let Some(local_tag) = tag_opt {
        let qname = qualify_tag(ctx.ns_pfx, &local_tag);
        if body_buf.is_empty() {
            let _ignored = write!(out, "<{qname}{attr_buf}/>");
        } else {
            let _ignored = write!(out, "<{qname}{attr_buf}>{body_buf}</{qname}>");
        }
    } else {
        out.push_str(&body_buf);
    }
    true
}

/// Emits a single subordinate child of an XML group into `attr_buf` or `body_buf`.
///
/// # Arguments
/// * `ch` - Child node.
/// * `ctx` - Mutable XML emission context.
/// * `attr_buf` - Attribute accumulator.
/// * `body_buf` - Element body accumulator.
pub(super) fn emit_xml_group_child(
    ch: &CobolGenNode,
    ctx: &mut XmlEmitCtx<'_>,
    attr_buf: &mut String,
    body_buf: &mut String,
) -> bool {
    let placement = effective_xml_placement(ch, ctx.opts);
    match (&ch.kind, placement) {
        (
            CobolGenNodeKind::Elementary {
                category,
                formatted,
                raw_bytes,
            },
            XmlNodePlacement::Attribute,
        ) => {
            let Some(attr_local) = resolve_xml_tag_name(ch, &ctx.opts.name_overrides) else {
                return false;
            };
            if should_suppress_cobol_leaf(
                ch.field_id,
                *category,
                XmlNodePlacement::Attribute,
                formatted,
                raw_bytes,
                &ctx.opts.field_suppress,
                &ctx.opts.generic_suppress,
            ) {
                return false;
            }
            let FormattedXmlScalar::Text(val) =
                format_xml_scalar(*category, formatted, raw_bytes, ctx.opts.decimal_sep)
            else {
                return false;
            };
            attr_buf.push(' ');
            attr_buf.push_str(&attr_local);
            attr_buf.push('=');
            attr_buf.push(CH_DQUOTE);
            push_xml_attr(&val, attr_buf);
            attr_buf.push(CH_DQUOTE);
            true
        }
        (
            CobolGenNodeKind::Elementary {
                category,
                formatted,
                raw_bytes,
            },
            XmlNodePlacement::Content,
        ) => {
            if should_suppress_cobol_leaf(
                ch.field_id,
                *category,
                XmlNodePlacement::Content,
                formatted,
                raw_bytes,
                &ctx.opts.field_suppress,
                &ctx.opts.generic_suppress,
            ) {
                return false;
            }
            let FormattedXmlScalar::Text(val) =
                format_xml_scalar(*category, formatted, raw_bytes, ctx.opts.decimal_sep)
            else {
                return false;
            };
            push_xml_text(&val, body_buf);
            true
        }
        _ => emit_xml_node(ch, ctx, NodeDepth::Child, body_buf),
    }
}

/// Computes the effective [`XmlNodePlacement`] for `child`.
///
/// # Arguments
/// * `child` - Subordinate node.
/// * `opts` - Generation options.
pub(super) fn effective_xml_placement(
    child: &CobolGenNode,
    opts: &CobolXmlGenOptions,
) -> XmlNodePlacement {
    if let Some(&ov) = opts.type_overrides.get(&child.field_id) {
        return ov;
    }
    if matches!(child.kind, CobolGenNodeKind::Elementary { .. })
        && opts.attr_mode == XmlAttributeMode::WithAttributes
    {
        XmlNodePlacement::Attribute
    } else {
        XmlNodePlacement::Element
    }
}

/// Qualifies `local` with optional `prefix`.
///
/// # Arguments
/// * `prefix` - Optional namespace prefix.
/// * `local` - Local tag name.
pub(super) fn qualify_tag(prefix: Option<&str>, local: &str) -> String {
    prefix.map_or_else(|| local.to_owned(), |p| format!("{p}:{local}"))
}

/// Formats root `xmlns` attribute declaration if active.
///
/// # Arguments
/// * `depth` - `Root` vs `Child`.
/// * `ns_uri` - Optional namespace URI.
/// * `ns_pfx` - Optional namespace prefix.
pub(super) fn root_xmlns_attr(
    depth: NodeDepth,
    ns_uri: Option<&str>,
    ns_pfx: Option<&str>,
) -> String {
    if depth != NodeDepth::Root {
        return String::new();
    }
    let Some(uri) = ns_uri else {
        return String::new();
    };
    let mut s = String::new();
    if let Some(pfx) = ns_pfx {
        let _ignored = write!(s, " xmlns:{pfx}={CH_DQUOTE}");
    } else {
        let _ignored = write!(s, " xmlns={CH_DQUOTE}");
    }
    push_xml_attr(uri, &mut s);
    s.push(CH_DQUOTE);
    s
}

impl Default for CobolJsonGenOptions {
    /// Returns default `JSON GENERATE` options (`Period` decimal separator, no overrides).
    fn default() -> Self {
        Self {
            decimal_sep: DecimalSepMode::Period,
            name_overrides: BTreeMap::new(),
            field_suppress: BTreeMap::new(),
            generic_suppress: Vec::new(),
        }
    }
}

/// Generates COBOL JSON into `dest`, returning `(JSON-CODE, full_count)`.
///
/// # Arguments
/// * `root` - Root [`CobolGenNode`] hierarchy.
/// * `opts` - [`CobolJsonGenOptions`] configuration.
/// * `dest` - Destination COBOL receiving buffer.
#[must_use]
pub fn cobol_json_generate_into_buffer(
    root: &CobolGenNode,
    opts: &CobolJsonGenOptions,
    dest: &mut [u8],
) -> CobolJsonGenResult {
    let mut out = String::new();
    let root_val = render_json_value(root, opts, NodeDepth::Root).unwrap_or_default();
    match resolve_json_prop_name(root, &opts.name_overrides) {
        Some(prop) => {
            out.push('{');
            escape_json_string_into(&mut out, &prop);
            out.push(':');
            out.push_str(&root_val);
            out.push('}');
        }
        None => out.push_str(&root_val),
    }

    let full_count = out.len();
    let payload = out.as_bytes();
    if full_count <= dest.len() {
        for (d, &s) in dest.iter_mut().zip(payload.iter()) {
            *d = s;
        }
        for d in dest.iter_mut().skip(full_count) {
            *d = b' ';
        }
        CobolJsonGenResult {
            json_code: JsonCode::ZERO,
            full_count,
        }
    } else {
        for (d, &s) in dest.iter_mut().zip(payload.iter()) {
            *d = s;
        }
        CobolJsonGenResult {
            json_code: JsonCode::new(1),
            full_count,
        }
    }
}

/// Resolves JSON property name (`None` when `FILLER` or `NAME IS OMITTED`).
///
/// # Arguments
/// * `node` - Target node.
/// * `overrides` - Field-ID name overrides.
pub(super) fn resolve_json_prop_name(
    node: &CobolGenNode,
    overrides: &BTreeMap<u32, NameOverride>,
) -> Option<String> {
    match overrides.get(&node.field_id) {
        Some(NameOverride::Omitted) => None,
        Some(NameOverride::Rename(s)) => Some(s.clone()),
        None => {
            if node.raw_name.eq_ignore_ascii_case("FILLER") || node.raw_name.is_empty() {
                None
            } else {
                Some(node.raw_name.clone())
            }
        }
    }
}

/// Renders the JSON value representation of `node`, or `None` if suppressed.
///
/// # Arguments
/// * `node` - Current node.
/// * `opts` - JSON generation options.
/// * `depth` - `Root` vs `Child`.
pub(super) fn render_json_value(
    node: &CobolGenNode,
    opts: &CobolJsonGenOptions,
    depth: NodeDepth,
) -> Option<String> {
    let is_root = depth == NodeDepth::Root;
    if !is_root
        && opts
            .field_suppress
            .get(&node.field_id)
            .is_some_and(|m| m.bits() == 0)
    {
        return None;
    }
    match &node.kind {
        CobolGenNodeKind::Elementary {
            category,
            formatted,
            raw_bytes,
        } => {
            if !is_root
                && should_suppress_cobol_leaf(
                    node.field_id,
                    *category,
                    XmlNodePlacement::Element,
                    formatted,
                    raw_bytes,
                    &opts.field_suppress,
                    &opts.generic_suppress,
                )
            {
                return None;
            }
            let mut val = String::new();
            match category {
                CobolGenCategory::Alphanumeric(just) => {
                    let s = String::from_utf8_lossy(raw_bytes);
                    let trimmed = trim_cobol_alpha(&s, *just);
                    escape_json_string_into(&mut val, &trimmed);
                }
                CobolGenCategory::Numeric => {
                    if opts.decimal_sep == DecimalSepMode::Comma {
                        val.push_str(&formatted.replace('.', ","));
                    } else {
                        val.push_str(formatted);
                    }
                }
                CobolGenCategory::NumericEdited => {
                    escape_json_string_into(&mut val, formatted);
                }
                CobolGenCategory::Boolean => {
                    val.push_str(if formatted == "true" { "true" } else { "false" });
                }
            }
            Some(val)
        }
        CobolGenNodeKind::Table { occurrences } => {
            let mut elems = Vec::new();
            for occ in occurrences {
                if let Some(v) = render_json_value(occ, opts, NodeDepth::Child) {
                    elems.push(v);
                }
            }
            if elems.is_empty() && !is_root {
                return None;
            }
            Some(format!("[{}]", elems.join(",")))
        }
        CobolGenNodeKind::Group { children } => {
            let mut props = Vec::new();
            collect_json_group_props(children, opts, &mut props);
            if props.is_empty() && !is_root {
                return None;
            }
            Some(format!("{{{}}}", props.join(",")))
        }
    }
}

/// Collects `"key":value` pairs for group `children`, flattening `OMITTED`/`FILLER` subgroups.
///
/// # Arguments
/// * `children` - Subordinate group nodes.
/// * `opts` - JSON generation options.
/// * `props` - Output `"key":value` accumulator.
pub(super) fn collect_json_group_props(
    children: &[CobolGenNode],
    opts: &CobolJsonGenOptions,
    props: &mut Vec<String>,
) {
    for ch in children {
        if opts
            .field_suppress
            .get(&ch.field_id)
            .is_some_and(|m| m.bits() == 0)
        {
            continue;
        }
        match resolve_json_prop_name(ch, &opts.name_overrides) {
            Some(prop) => {
                if let Some(val) = render_json_value(ch, opts, NodeDepth::Child) {
                    let mut entry = String::new();
                    escape_json_string_into(&mut entry, &prop);
                    entry.push(':');
                    entry.push_str(&val);
                    props.push(entry);
                }
            }
            None => {
                if let CobolGenNodeKind::Group { children: sub } = &ch.kind {
                    collect_json_group_props(sub, opts, props);
                }
            }
        }
    }
}

impl StreamFlags {
    /// `START-OF-DOCUMENT` has been queued.
    pub(super) const STARTED_DOC: u8 = 1 << 0;
    /// Root element has been closed.
    pub(super) const CLOSED_ROOT: u8 = 1 << 1;
    /// Current character run emitted at least one `>= 300`-byte split.
    pub(super) const TEXT_SPLIT: u8 = 1 << 2;
    /// Session terminated via exception or `-1`.
    pub(super) const HAD_EXC: u8 = 1 << 3;
    /// Reset `XML-EVENT` to spaces on exit (`XML-CODE == -1`).
    pub(super) const CLEAR_EVENT: u8 = 1 << 4;
    /// Stream has finished.
    pub(super) const DONE: u8 = 1 << 5;

    /// Returns `true` when `bit` is set.
    ///
    /// # Arguments
    ///
    /// * `bit` - Single-bit flag mask to test.
    pub(super) const fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    /// Sets `bit`.
    ///
    /// # Arguments
    ///
    /// * `bit` - Single-bit flag mask to set.
    pub(super) const fn set(&mut self, bit: u8) {
        self.0 |= bit;
    }

    /// Clears `bit`.
    ///
    /// # Arguments
    ///
    /// * `bit` - Single-bit flag mask to clear.
    pub(super) const fn clear(&mut self, bit: u8) {
        self.0 &= !bit;
    }
}
