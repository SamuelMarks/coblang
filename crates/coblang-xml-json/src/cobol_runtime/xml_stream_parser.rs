//! Cohesive `xml_stream_parser` submodule for `cobol_runtime`.

use super::{
    AttrPairList, AwaitKind, CH_CR, CH_DQUOTE, CH_LF, CH_SQUOTE, CH_TAB, CobolXmlPostAction,
    CobolXmlStreamEvent, CobolXmlStreamMode, CobolXmlStreamParser, EofState, OpenElemHead,
    STREAM_TEXT_SPLIT_THRESHOLD, StreamFlags, TagClosing, XML_CODE_FATAL_SYNTAX,
    XML_CODE_UNDECLARED_ATTR_NS, XML_CODE_UNDECLARED_ELEM_NS,
};
use crate::xml_gen::is_valid_xml_ncname;
use crate::xml_parse::is_valid_xml_char;
use crate::xml_validate::{CompiledXmlSchema, XMLSS_ERR_UNEXPECTED_ELEMENT, XmlSchemaValidator};
use std::collections::VecDeque;

impl CobolXmlStreamParser {
    /// Creates a new streaming `XML PARSE` session.
    ///
    /// # Arguments
    /// * `source_file` - Source filename for runtime warnings.
    /// * `source_line` - 1-based line number of `XML PARSE`.
    /// * `mode` - `Xmlss` or `Compat`.
    #[must_use]
    pub fn new(source_file: String, source_line: u32, mode: CobolXmlStreamMode) -> Self {
        Self {
            source_file,
            source_line,
            mode,
            buf: String::new(),
            queue: VecDeque::new(),
            elem_stack: Vec::new(),
            ns_bindings: vec![(
                String::from("xml"),
                String::from("http://www.w3.org/XML/1998/namespace"),
            )],
            text_accum: String::new(),
            await_kind: AwaitKind::Normal,
            flags: StreamFlags::default(),
            validator: None,
        }
    }

    /// Compiles and attaches a W3C XSD or XML DTD schema text for `VALIDATING WITH`.
    ///
    /// When `schema_text` fails to compile, queues a terminal `EXCEPTION` event so the
    /// COBOL `PROCESSING PROCEDURE` and `ON EXCEPTION` handler receive a deterministic failure.
    ///
    /// # Arguments
    /// * `schema_text` - Raw `UTF-8` W3C XML Schema (`xs:schema`) or XML DTD (`<!ELEMENT>`) text.
    /// * `schema_label` - Display label or filename for diagnostics.
    pub fn attach_schema_text(&mut self, schema_text: &str, schema_label: &str) {
        match CompiledXmlSchema::compile(schema_text, schema_label) {
            Ok(schema) => {
                self.validator = Some(XmlSchemaValidator::new(schema));
            }
            Err(err) => {
                self.push_validation_exception(
                    XMLSS_ERR_UNEXPECTED_ELEMENT.raw(),
                    &err.to_string(),
                );
            }
        }
    }

    /// Queues a non-recoverable `EXCEPTION` event with an explicit `XMLPARSE(XMLSS)` `XML-CODE`.
    ///
    /// # Arguments
    /// * `xml_code` - Non-zero `XML-CODE` exception value.
    /// * `detail` - Diagnostic detail text placed in `XML-TEXT`.
    pub fn push_validation_exception(&mut self, xml_code: i32, detail: &str) {
        self.queue.push_back(CobolXmlStreamEvent {
            event_name: "EXCEPTION",
            xml_code,
            xml_information: 0,
            xml_text: detail.to_owned(),
            xml_namespace: String::new(),
            xml_namespace_prefix: String::new(),
            stderr_warning: None,
        });
    }

    /// Appends an input segment to the streaming buffer.
    ///
    /// # Arguments
    /// * `bytes` - Raw input slice from the COBOL source operand.
    pub fn feed_segment(&mut self, bytes: &[u8]) {
        self.buf.push_str(&String::from_utf8_lossy(bytes));
    }

    /// Polls the next [`CobolXmlStreamEvent`], or `None` when parsing is complete.
    pub fn next_event(&mut self) -> Option<CobolXmlStreamEvent> {
        if self.flags.has(StreamFlags::DONE) {
            return None;
        }
        if self.queue.is_empty() {
            self.pump_scanner(EofState::SegmentBoundary);
        }
        self.queue.pop_front().map(|mut ev| {
            if ev.event_name != "EXCEPTION"
                && let Some(validator) = self.validator.as_mut()
                && let Err(val_code) = validator.observe_event_name(ev.event_name, &ev.xml_text)
            {
                self.queue.clear();
                ev = CobolXmlStreamEvent {
                    event_name: "EXCEPTION",
                    xml_code: val_code.raw(),
                    xml_information: 0,
                    xml_text: ev.xml_text,
                    xml_namespace: ev.xml_namespace,
                    xml_namespace_prefix: ev.xml_namespace_prefix,
                    stderr_warning: None,
                };
            }
            if ev.event_name == "END-OF-INPUT" {
                self.await_kind = AwaitKind::EndOfInput;
            } else if ev.event_name == "EXCEPTION"
                && matches!(
                    ev.xml_code,
                    XML_CODE_UNDECLARED_ATTR_NS | XML_CODE_UNDECLARED_ELEM_NS
                )
            {
                self.await_kind = AwaitKind::RecoverableException;
            } else {
                self.await_kind = AwaitKind::Normal;
                if ev.event_name == "EXCEPTION" {
                    self.flags.set(StreamFlags::HAD_EXC | StreamFlags::DONE);
                } else if ev.event_name == "END-OF-DOCUMENT" {
                    self.flags.set(StreamFlags::DONE);
                }
            }
            ev
        })
    }

    /// Evaluates `XML-CODE` after the COBOL `PROCESSING PROCEDURE` finishes an event.
    ///
    /// # Arguments
    /// * `xml_code_after` - Current value of `XML-CODE` special register.
    pub fn after_handler(&mut self, xml_code_after: i32) -> CobolXmlPostAction {
        if xml_code_after == -1 {
            self.flags
                .set(StreamFlags::HAD_EXC | StreamFlags::CLEAR_EVENT | StreamFlags::DONE);
            return CobolXmlPostAction::Finished;
        }
        let kind = self.await_kind;
        self.await_kind = AwaitKind::Normal;
        match kind {
            AwaitKind::EndOfInput => {
                if xml_code_after == 1 {
                    return CobolXmlPostAction::NeedMoreInput;
                }
                if xml_code_after != 0 {
                    self.flags.set(StreamFlags::HAD_EXC | StreamFlags::DONE);
                    return CobolXmlPostAction::Finished;
                }
                self.pump_scanner(EofState::Confirmed);
                CobolXmlPostAction::Continue
            }
            AwaitKind::RecoverableException => {
                if xml_code_after == 0 {
                    CobolXmlPostAction::Continue
                } else {
                    self.flags.set(StreamFlags::HAD_EXC | StreamFlags::DONE);
                    CobolXmlPostAction::Finished
                }
            }
            AwaitKind::Normal => {
                if self.flags.has(StreamFlags::DONE) {
                    CobolXmlPostAction::Finished
                } else if xml_code_after != 0 {
                    self.flags.set(StreamFlags::HAD_EXC | StreamFlags::DONE);
                    CobolXmlPostAction::Finished
                } else {
                    CobolXmlPostAction::Continue
                }
            }
        }
    }

    /// Returns `true` if `ON EXCEPTION` should execute when `XML PARSE` finishes.
    #[must_use]
    pub const fn had_exception(&self) -> bool {
        self.flags.has(StreamFlags::HAD_EXC)
    }

    /// Returns `true` if `XML-EVENT` should be reset to spaces (`XML-CODE == -1` abort).
    #[must_use]
    pub const fn clear_event_on_exit(&self) -> bool {
        self.flags.has(StreamFlags::CLEAR_EVENT)
    }

    /// Advances lexical scanning until at least one event is queued.
    ///
    /// # Arguments
    /// * `eof` - Segment boundary vs confirmed end-of-stream.
    pub(super) fn pump_scanner(&mut self, eof: EofState) {
        let eof_confirmed = eof == EofState::Confirmed;
        while self.queue.is_empty() {
            if !self.flags.has(StreamFlags::STARTED_DOC) {
                if self.defer_until_xml_decl_ready(eof_confirmed) {
                    return;
                }
                self.flags.set(StreamFlags::STARTED_DOC);
                self.push_simple_event("START-OF-DOCUMENT", "");
                if self.buf.starts_with("<?xml")
                    && self
                        .buf
                        .get(5..)
                        .is_some_and(|r| r.starts_with(char::is_whitespace) || r.starts_with("?>"))
                {
                    if !self.scan_xml_decl() {
                        return;
                    }
                    continue;
                }
            }

            if self.elem_stack.is_empty() {
                let ws_len = self
                    .buf
                    .bytes()
                    .take_while(|&b| matches!(b, b' ' | 0x09 | 0x0D | 0x0A))
                    .count();
                if ws_len > 0 {
                    self.buf.drain(..ws_len);
                    continue;
                }
            }

            if self.buf.is_empty() {
                if eof_confirmed {
                    self.finalize_eof();
                } else {
                    self.push_end_of_input_or_finish();
                }
                return;
            }

            if self.buf.starts_with('<') {
                if !self.scan_markup_construct(eof) {
                    return;
                }
            } else if self.elem_stack.is_empty() {
                self.push_fatal_syntax(68, "StartTag: invalid element name");
                return;
            } else if !self.scan_character_data(eof) {
                return;
            }
        }
    }

    /// Defers `START-OF-DOCUMENT` via `END-OF-INPUT` if `<?xml ...?>` is split across segments.
    ///
    /// # Arguments
    /// * `eof_confirmed` - Whether input stream is finished.
    pub(super) fn defer_until_xml_decl_ready(&mut self, eof_confirmed: bool) -> bool {
        if eof_confirmed {
            return false;
        }
        let needs_more = (self.buf.starts_with("<?xml")
            && self
                .buf
                .get(5..)
                .is_none_or(|r| r.starts_with(char::is_whitespace) || r.is_empty())
            && !self.buf.contains("?>"))
            || ("<?xml".starts_with(self.buf.as_str()) && !self.buf.is_empty());
        if needs_more {
            self.push_end_of_input_or_finish();
        }
        needs_more
    }

    /// Scans `<?xml ... ?>` at the start of `self.buf`.
    pub(super) fn scan_xml_decl(&mut self) -> bool {
        let Some(end_idx) = self.buf.find("?>") else {
            self.push_fatal_syntax(68, "ParsePI: PI xml space expected");
            return false;
        };
        let inside = self.buf.get(5..end_idx).unwrap_or("").trim().to_owned();
        self.buf.drain(..end_idx + 2);
        let Some(attrs) = parse_tag_attrs(&inside) else {
            self.push_fatal_syntax(68, "String not started");
            return false;
        };
        for (k, v) in attrs {
            match k.as_str() {
                "version" => self.push_simple_event("VERSION-INFORMATION", &v),
                "encoding" => self.push_simple_event("ENCODING-DECLARATION", &v),
                "standalone" => self.push_simple_event("STANDALONE-DECLARATION", &v),
                _ => {}
            }
        }
        true
    }

    /// Scans a `<...>` construct, deferring to `END-OF-INPUT` if split across segments.
    ///
    /// # Arguments
    /// * `eof` - Segment boundary vs confirmed end-of-stream.
    pub(super) fn scan_markup_construct(&mut self, eof: EofState) -> bool {
        let eof_confirmed = eof == EofState::Confirmed;
        if !self.text_accum.is_empty()
            && !"<![CDATA[".starts_with(self.buf.as_str())
            && !self.buf.starts_with("<![CDATA[")
        {
            self.flush_pending_text();
            return true;
        }
        if self.buf.starts_with("<!--")
            || self.buf.starts_with("<![CDATA[")
            || self.buf.starts_with("<?")
            || self.buf.starts_with("<!DOCTYPE")
        {
            return self.scan_special_markup(eof_confirmed);
        }
        if !eof_confirmed && is_incomplete_lt_prefix(&self.buf) {
            self.push_end_of_input_or_finish();
            return false;
        }
        if self.buf.starts_with("</>") {
            self.push_fatal_syntax(68, "StartTag: invalid element name");
            return false;
        }
        let Some(close_idx) = find_tag_close(&self.buf) else {
            if eof_confirmed {
                self.push_fatal_syntax(68, "Unclosed tag");
            } else {
                self.push_end_of_input_or_finish();
            }
            return false;
        };
        self.flush_pending_text();
        let raw_tag = self.buf.get(1..close_idx).unwrap_or("").to_owned();
        self.buf.drain(..=close_idx);
        if let Some(end_name_raw) = raw_tag.strip_prefix('/') {
            self.scan_close_tag(end_name_raw.trim())
        } else {
            self.scan_open_tag(&raw_tag)
        }
    }

    /// Scans `<!--...-->`, `<![CDATA[...]]>`, `<?...?>`, or `<!DOCTYPE ...>`.
    ///
    /// # Arguments
    /// * `eof_confirmed` - Whether input stream is finished.
    pub(super) fn scan_special_markup(&mut self, eof_confirmed: bool) -> bool {
        if self.buf.starts_with("<!--") {
            let Some(end) = self.buf.find("-->") else {
                self.on_incomplete(eof_confirmed, "Comment not terminated");
                return false;
            };
            self.flush_pending_text();
            let text = self.buf.get(4..end).unwrap_or("").to_owned();
            self.buf.drain(..end + 3);
            self.push_simple_event("COMMENT", &text);
            return true;
        }
        if self.buf.starts_with("<![CDATA[") {
            let Some(end) = self.buf.find("]]>") else {
                self.on_incomplete(eof_confirmed, "CData section not finished");
                return false;
            };
            if self.elem_stack.is_empty() {
                self.push_fatal_syntax(68, "StartTag: invalid element name");
                return false;
            }
            self.flush_pending_text();
            let cdata = self.buf.get(9..end).unwrap_or("").to_owned();
            self.buf.drain(..end + 3);
            self.push_simple_event("START-OF-CDATA-SECTION", "");
            self.push_content_event(cdata, 1);
            self.push_simple_event("END-OF-CDATA-SECTION", "");
            return true;
        }
        if self.buf.starts_with("<?") {
            let Some(end) = self.buf.find("?>") else {
                self.on_incomplete(eof_confirmed, "ParsePI: never end");
                return false;
            };
            self.flush_pending_text();
            let body = self.buf.get(2..end).unwrap_or("").to_owned();
            self.buf.drain(..end + 2);
            let trimmed = body.trim_start();
            let tgt_len = trimmed
                .bytes()
                .take_while(|b| !b.is_ascii_whitespace())
                .count();
            let target = trimmed.get(..tgt_len).unwrap_or("");
            let data = trimmed.get(tgt_len..).unwrap_or("").trim_start();
            if target.is_empty() || target.eq_ignore_ascii_case("xml") {
                self.push_fatal_syntax(
                    68,
                    "XML declaration allowed only at the start of the document",
                );
                return false;
            }
            self.push_simple_event("PROCESSING-INSTRUCTION-TARGET", target);
            self.push_simple_event("PROCESSING-INSTRUCTION-DATA", data);
            return true;
        }
        let Some(end) = find_doctype_close(&self.buf) else {
            self.on_incomplete(eof_confirmed, "DOCTYPE improperly terminated");
            return false;
        };
        let raw = self.buf.get(..=end).unwrap_or("").to_owned();
        self.buf.drain(..=end);
        self.push_simple_event("DOCUMENT-TYPE-DECLARATION", &raw);
        true
    }

    /// Emits fatal syntax error if `eof_confirmed`, otherwise `END-OF-INPUT`.
    ///
    /// # Arguments
    /// * `eof_confirmed` - Whether input stream is finished.
    /// * `msg` - Diagnostic message when truncated at EOF.
    pub(super) fn on_incomplete(&mut self, eof_confirmed: bool, msg: &str) {
        if eof_confirmed {
            self.push_fatal_syntax(68, msg);
        } else {
            self.push_end_of_input_or_finish();
        }
    }

    /// Processes a closing `</qname>` tag.
    ///
    /// # Arguments
    /// * `qname` - Trimmed element `QName` after `/`.
    pub(super) fn scan_close_tag(&mut self, qname: &str) -> bool {
        let Some((open_local, open_pfx, open_ns, saved_ns_len)) = self.elem_stack.pop() else {
            self.push_fatal_syntax(68, "StartTag: invalid element name");
            return false;
        };
        let (end_pfx, end_local) = split_qname(qname);
        if end_pfx != open_pfx || end_local != open_local {
            self.push_fatal_syntax(68, "Opening and ending tag mismatch");
            return false;
        }
        self.queue.push_back(CobolXmlStreamEvent {
            event_name: "END-OF-ELEMENT",
            xml_code: 0,
            xml_information: 0,
            xml_text: open_local,
            xml_namespace: open_ns,
            xml_namespace_prefix: open_pfx,
            stderr_warning: None,
        });
        self.ns_bindings.truncate(saved_ns_len);
        if self.elem_stack.is_empty() {
            self.flags.set(StreamFlags::CLOSED_ROOT);
        }
        true
    }

    /// Processes an opening `<qname ...>` or self-closing `<qname .../>` tag.
    ///
    /// # Arguments
    /// * `raw_tag` - Substring inside `<` and `>`.
    pub(super) fn scan_open_tag(&mut self, raw_tag: &str) -> bool {
        let is_empty_elem = raw_tag.ends_with('/');
        let inner = if is_empty_elem {
            raw_tag.get(..raw_tag.len().saturating_sub(1)).unwrap_or("")
        } else {
            raw_tag
        };
        let trimmed = inner.trim();
        let name_len = trimmed
            .bytes()
            .take_while(|b| !b.is_ascii_whitespace())
            .count();
        let elem_qname = trimmed.get(..name_len).unwrap_or("");
        if !is_valid_qname(elem_qname) {
            self.push_fatal_syntax(68, "StartTag: invalid element name");
            return false;
        }
        let attr_part = trimmed.get(name_len..).unwrap_or("");
        let Some(raw_attrs) = parse_tag_attrs(attr_part) else {
            self.push_fatal_syntax(68, "Specification mandates value for attribute");
            return false;
        };

        let saved_ns_len = self.ns_bindings.len();
        let (ns_decls, normal_attrs) = self.bind_xmlns_attrs(raw_attrs);
        let (elem_pfx, elem_local) = split_qname(elem_qname);
        let resolved_attrs = self.resolve_tag_attrs(elem_local, normal_attrs);
        let elem_ns = self.resolve_elem_ns(elem_qname, elem_pfx, elem_local);
        let head = OpenElemHead {
            local: elem_local,
            prefix: elem_pfx,
            ns: &elem_ns,
            closing: if is_empty_elem {
                TagClosing::SelfClosing
            } else {
                TagClosing::Paired
            },
            saved_ns_len,
        };
        self.emit_open_tag_events(&head, ns_decls, resolved_attrs);
        true
    }

    /// Partition `xmlns` declarations from ordinary attributes and pushes namespace bindings.
    ///
    /// # Arguments
    /// * `raw_attrs` - Parsed `(name, value)` attribute pairs.
    pub(super) fn bind_xmlns_attrs(
        &mut self,
        raw_attrs: AttrPairList,
    ) -> (AttrPairList, AttrPairList) {
        let mut ns_decls = Vec::new();
        let mut normal_attrs = Vec::new();
        for (ak, av) in raw_attrs {
            if ak == "xmlns" {
                self.ns_bindings.push((String::new(), av.clone()));
                ns_decls.push((String::new(), av));
            } else if let Some(pfx) = ak.strip_prefix("xmlns:") {
                self.ns_bindings.push((pfx.to_owned(), av.clone()));
                ns_decls.push((pfx.to_owned(), av));
            } else {
                normal_attrs.push((ak, av));
            }
        }
        (ns_decls, normal_attrs)
    }

    /// Resolves namespaces on non-`xmlns` attributes, queuing `264192` warnings when undeclared.
    ///
    /// # Arguments
    /// * `elem_local` - Enclosing element local name.
    /// * `normal_attrs` - Ordinary `(qname, value)` attributes.
    pub(super) fn resolve_tag_attrs(
        &mut self,
        elem_local: &str,
        normal_attrs: Vec<(String, String)>,
    ) -> Vec<(String, String, String, String)> {
        let mut out = Vec::with_capacity(normal_attrs.len());
        for (ak, av) in normal_attrs {
            let (apfx, alocal) = split_qname(&ak);
            let ans = if apfx.is_empty() {
                String::new()
            } else if let Some(uri) = self.lookup_ns(apfx) {
                uri.to_owned()
            } else {
                let warn = format!(
                    "libcob: {}:{}: warning: XML PARSE recoverable error (201): Namespace prefix {apfx} for {alocal} on {elem_local} is not defined",
                    self.source_file, self.source_line
                );
                self.queue.push_back(CobolXmlStreamEvent {
                    event_name: "EXCEPTION",
                    xml_code: XML_CODE_UNDECLARED_ATTR_NS,
                    xml_information: 0,
                    xml_text: ak.clone(),
                    xml_namespace: String::new(),
                    xml_namespace_prefix: String::new(),
                    stderr_warning: Some(warn),
                });
                String::new()
            };
            out.push((alocal.to_owned(), apfx.to_owned(), ans, av));
        }
        out
    }

    /// Resolves element namespace URI, queuing `264193` recoverable warning when undeclared.
    ///
    /// # Arguments
    /// * `elem_qname` - Full element `QName`.
    /// * `elem_pfx` - Element prefix.
    /// * `elem_local` - Element local name.
    pub(super) fn resolve_elem_ns(
        &mut self,
        elem_qname: &str,
        elem_pfx: &str,
        elem_local: &str,
    ) -> String {
        if elem_pfx.is_empty() {
            self.lookup_ns("").unwrap_or("").to_owned()
        } else if let Some(uri) = self.lookup_ns(elem_pfx) {
            uri.to_owned()
        } else {
            let warn = format!(
                "libcob: {}:{}: warning: XML PARSE recoverable error (201): Namespace prefix {elem_pfx} on {elem_local} is not defined",
                self.source_file, self.source_line
            );
            self.queue.push_back(CobolXmlStreamEvent {
                event_name: "EXCEPTION",
                xml_code: XML_CODE_UNDECLARED_ELEM_NS,
                xml_information: 0,
                xml_text: elem_qname.to_owned(),
                xml_namespace: String::new(),
                xml_namespace_prefix: String::new(),
                stderr_warning: Some(warn),
            });
            String::new()
        }
    }

    /// Queues `START-OF-ELEMENT`, `NAMESPACE-DECLARATION`, `ATTRIBUTE-*`, and optional `END-OF-ELEMENT`.
    ///
    /// # Arguments
    /// * `head` - Parsed element name/namespace header.
    /// * `ns_decls` - `xmlns` declarations on this tag.
    /// * `resolved_attrs` - Resolved attributes `(local, pfx, ns, val)`.
    pub(super) fn emit_open_tag_events(
        &mut self,
        head: &OpenElemHead<'_>,
        ns_decls: Vec<(String, String)>,
        resolved_attrs: Vec<(String, String, String, String)>,
    ) {
        self.queue.push_back(CobolXmlStreamEvent {
            event_name: "START-OF-ELEMENT",
            xml_code: 0,
            xml_information: 0,
            xml_text: head.local.to_owned(),
            xml_namespace: head.ns.to_owned(),
            xml_namespace_prefix: head.prefix.to_owned(),
            stderr_warning: None,
        });
        if self.mode == CobolXmlStreamMode::Xmlss {
            for (dpfx, duri) in ns_decls {
                self.queue.push_back(CobolXmlStreamEvent {
                    event_name: "NAMESPACE-DECLARATION",
                    xml_code: 0,
                    xml_information: 0,
                    xml_text: String::new(),
                    xml_namespace: duri,
                    xml_namespace_prefix: dpfx,
                    stderr_warning: None,
                });
            }
        }
        for (alocal, apfx, ans, aval) in resolved_attrs {
            self.queue.push_back(CobolXmlStreamEvent {
                event_name: "ATTRIBUTE-NAME",
                xml_code: 0,
                xml_information: 0,
                xml_text: alocal,
                xml_namespace: ans,
                xml_namespace_prefix: apfx,
                stderr_warning: None,
            });
            self.queue.push_back(CobolXmlStreamEvent {
                event_name: "ATTRIBUTE-CHARACTERS",
                xml_code: 0,
                xml_information: 0,
                xml_text: aval,
                xml_namespace: String::new(),
                xml_namespace_prefix: String::new(),
                stderr_warning: None,
            });
        }
        if head.closing == TagClosing::SelfClosing {
            self.queue.push_back(CobolXmlStreamEvent {
                event_name: "END-OF-ELEMENT",
                xml_code: 0,
                xml_information: 0,
                xml_text: head.local.to_owned(),
                xml_namespace: head.ns.to_owned(),
                xml_namespace_prefix: head.prefix.to_owned(),
                stderr_warning: None,
            });
            self.ns_bindings.truncate(head.saved_ns_len);
            if self.elem_stack.is_empty() {
                self.flags.set(StreamFlags::CLOSED_ROOT);
            }
        } else {
            self.elem_stack.push((
                head.local.to_owned(),
                head.prefix.to_owned(),
                head.ns.to_owned(),
                head.saved_ns_len,
            ));
        }
    }

    /// Scans character data inside an open element up to `<` or segment end.
    ///
    /// # Arguments
    /// * `eof` - Segment boundary vs confirmed end-of-stream.
    pub(super) fn scan_character_data(&mut self, eof: EofState) -> bool {
        let eof_confirmed = eof == EofState::Confirmed;
        let lt_pos = self.buf.find('<').unwrap_or(self.buf.len());
        let chunk = self.buf.get(..lt_pos).unwrap_or("");
        let safe_end = if lt_pos == self.buf.len() && !eof_confirmed {
            chunk.rfind('&').map_or(lt_pos, |amp_rel| {
                if chunk.get(amp_rel..).unwrap_or("").contains(';') {
                    lt_pos
                } else {
                    amp_rel
                }
            })
        } else {
            lt_pos
        };

        if safe_end > 0 {
            let raw_piece = self.buf.get(..safe_end).unwrap_or("").to_owned();
            self.buf.drain(..safe_end);
            let Some(decoded) = decode_xml_entities(&raw_piece) else {
                self.push_fatal_syntax(68, "EntityRef: expecting ';'");
                return false;
            };
            self.text_accum.push_str(&decoded);
        }

        if self.buf.starts_with('<') {
            return true;
        }

        if self.text_accum.len() >= STREAM_TEXT_SPLIT_THRESHOLD {
            let split_txt = std::mem::take(&mut self.text_accum);
            self.flags.set(StreamFlags::TEXT_SPLIT);
            self.push_content_event(split_txt, 2);
            return true;
        }

        self.push_end_of_input_or_finish();
        false
    }

    /// Flushes buffered `CONTENT-CHARACTERS` prior to markup (`info = 1`).
    pub(super) fn flush_pending_text(&mut self) {
        if !self.text_accum.is_empty() || self.flags.has(StreamFlags::TEXT_SPLIT) {
            let txt = std::mem::take(&mut self.text_accum);
            self.flags.clear(StreamFlags::TEXT_SPLIT);
            self.push_content_event(txt, 1);
        }
    }

    /// Emits `END-OF-INPUT` in `Xmlss` mode or finalizes in `Compat` mode.
    pub(super) fn push_end_of_input_or_finish(&mut self) {
        if self.mode == CobolXmlStreamMode::Xmlss {
            self.push_simple_event("END-OF-INPUT", "");
        } else {
            self.finalize_eof();
        }
    }

    /// Finalizes end-of-document after the final segment is exhausted.
    pub(super) fn finalize_eof(&mut self) {
        if !self.elem_stack.is_empty() || !self.flags.has(StreamFlags::CLOSED_ROOT) {
            self.push_fatal_syntax(68, "Premature end of data in tag");
        } else {
            self.push_simple_event("END-OF-DOCUMENT", "");
        }
    }

    /// Queues a simple event with `xml_code = 0` and `xml_information = 0`.
    ///
    /// # Arguments
    /// * `event_name` - Static COBOL event name.
    /// * `text` - `XML-TEXT` payload.
    pub(super) fn push_simple_event(&mut self, event_name: &'static str, text: &str) {
        self.queue.push_back(CobolXmlStreamEvent {
            event_name,
            xml_code: 0,
            xml_information: 0,
            xml_text: text.to_owned(),
            xml_namespace: String::new(),
            xml_namespace_prefix: String::new(),
            stderr_warning: None,
        });
    }

    /// Queues a `CONTENT-CHARACTERS` event with `xml_information` (`1` or `2`).
    ///
    /// # Arguments
    /// * `text` - Decoded content string.
    /// * `info` - `1` (complete) or `2` (split).
    pub(super) fn push_content_event(&mut self, text: String, info: i32) {
        self.queue.push_back(CobolXmlStreamEvent {
            event_name: "CONTENT-CHARACTERS",
            xml_code: 0,
            xml_information: info,
            xml_text: text,
            xml_namespace: String::new(),
            xml_namespace_prefix: String::new(),
            stderr_warning: None,
        });
    }

    /// Queues a non-recoverable `EXCEPTION` event with `libcob` warning format.
    ///
    /// # Arguments
    /// * `err_num` - Libxml2-compatible numeric code (`68`).
    /// * `detail` - Diagnostic detail string.
    pub(super) fn push_fatal_syntax(&mut self, err_num: u32, detail: &str) {
        let warn = format!(
            "libcob: {}:{}: warning: XML PARSE non-recoverable error ({err_num}): {detail}",
            self.source_file, self.source_line
        );
        let msg = format!("unhandled internal XML non-recoverable error ({err_num}): {detail}");
        self.queue.push_back(CobolXmlStreamEvent {
            event_name: "EXCEPTION",
            xml_code: XML_CODE_FATAL_SYNTAX,
            xml_information: 0,
            xml_text: msg,
            xml_namespace: String::new(),
            xml_namespace_prefix: String::new(),
            stderr_warning: Some(warn),
        });
    }

    /// Resolves the innermost active namespace URI for `prefix`.
    ///
    /// # Arguments
    /// * `prefix` - Namespace prefix (`""` for default namespace).
    pub(super) fn lookup_ns(&self, prefix: &str) -> Option<&str> {
        self.ns_bindings
            .iter()
            .rev()
            .find(|(p, _)| p == prefix)
            .and_then(|(_, u)| if u.is_empty() { None } else { Some(u.as_str()) })
    }
}

/// Checks whether `buf` at segment end is a prefix of `<!--`, `<![CDATA[`, `<!DOCTYPE`, `<?`, or `</`.
///
/// # Arguments
/// * `buf` - Remaining input slice starting with `'<'`.
pub(super) fn is_incomplete_lt_prefix(buf: &str) -> bool {
    ["<!--", "<![CDATA[", "<!DOCTYPE", "<?", "</"]
        .iter()
        .any(|pat| pat.len() > buf.len() && pat.starts_with(buf))
}

/// Finds the closing `>` of a `<!DOCTYPE ...>` construct, respecting quotes and `[...]` internal subsets.
///
/// # Arguments
/// * `buf` - Input slice starting at `<!DOCTYPE`.
pub(super) fn find_doctype_close(buf: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut bracket_depth: usize = 0;
    for (idx, b) in buf.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == 0x22 || b == 0x27 => quote = Some(b),
            None if b == b'[' => bracket_depth += 1,
            None if b == b']' => bracket_depth = bracket_depth.saturating_sub(1),
            None if b == b'>' && bracket_depth == 0 => return Some(idx),
            Some(_) | None => {}
        }
    }
    None
}

/// Finds the closing `>` outside single/double quotes.
///
/// # Arguments
/// * `buf` - Input slice starting at `<`.
pub(super) fn find_tag_close(buf: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in buf.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            None if b == 0x22 || b == 0x27 => quote = Some(b),
            None if b == b'>' => return Some(idx),
            Some(_) | None => {}
        }
    }
    None
}

/// Splits `pfx:local` or `local`.
///
/// # Arguments
/// * `qname` - Qualified XML name.
pub(super) fn split_qname(qname: &str) -> (&str, &str) {
    if let Some((p, l)) = qname.split_once(':') {
        (p, l)
    } else {
        ("", qname)
    }
}

/// Checks XML 1.0 `QName` validity.
///
/// # Arguments
/// * `qname` - Candidate XML `QName`.
pub(super) fn is_valid_qname(qname: &str) -> bool {
    if qname.is_empty() {
        return false;
    }
    if let Some((p, l)) = qname.split_once(':') {
        is_valid_xml_ncname(p) && is_valid_xml_ncname(l)
    } else {
        is_valid_xml_ncname(qname)
    }
}

/// Parses XML tag attributes decoding entities and normalizing whitespace.
///
/// # Arguments
/// * `s` - Raw attribute substring inside an opening tag or XML declaration.
pub(super) fn parse_tag_attrs(mut s: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            return Some(out);
        }
        let (lhs, rhs) = s.split_once('=')?;
        let name = lhs.trim_end();
        if !is_valid_qname(name) {
            return None;
        }
        let after_eq = rhs.trim_start();
        let (qch, rest) = if let Some(r) = after_eq.strip_prefix(CH_DQUOTE) {
            (CH_DQUOTE, r)
        } else {
            let r = after_eq.strip_prefix(CH_SQUOTE)?;
            (CH_SQUOTE, r)
        };
        let (raw_val, rem) = rest.split_once(qch)?;
        let decoded = decode_attr_value(raw_val)?;
        out.push((name.to_owned(), decoded));
        s = rem;
    }
}

/// Decodes entities and normalizes literal whitespace in an attribute value.
///
/// # Arguments
/// * `raw` - Raw attribute value slice inside quotes.
pub(super) fn decode_attr_value(raw: &str) -> Option<String> {
    let normalized: String = raw
        .chars()
        .map(|c| {
            if c == CH_TAB || c == CH_CR || c == CH_LF {
                ' '
            } else {
                c
            }
        })
        .collect();
    decode_xml_entities(&normalized)
}

/// Decodes `&lt;`, `&gt;`, `&amp;`, `&apos;`, `&quot;`, `&#...;`, and `&#x...;`, normalizing CR/LF.
///
/// # Arguments
/// * `raw` - Raw XML character data or normalized attribute slice.
pub(super) fn decode_xml_entities(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == CH_CR {
            if chars.peek() == Some(&CH_LF) {
                let _ignored = chars.next();
            }
            out.push(CH_LF);
        } else if ch == '&' {
            let mut ent = String::new();
            let mut closed = false;
            for ec in chars.by_ref() {
                if ec == ';' {
                    closed = true;
                    break;
                }
                ent.push(ec);
            }
            if !closed {
                return None;
            }
            let decoded = match ent.as_str() {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "apos" => CH_SQUOTE,
                "quot" => CH_DQUOTE,
                _ => {
                    let cp = if let Some(hex) =
                        ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X"))
                    {
                        u32::from_str_radix(hex, 16).ok()?
                    } else {
                        let dec = ent.strip_prefix('#')?;
                        dec.parse::<u32>().ok()?
                    };
                    let c = char::from_u32(cp)?;
                    if !is_valid_xml_char(c) {
                        return None;
                    }
                    c
                }
            };
            out.push(decoded);
        } else {
            out.push(ch);
        }
    }
    Some(out)
}
