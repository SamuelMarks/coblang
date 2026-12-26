//! Cohesive `oo_runtime_abi` submodule for `xml_json_oo_abi`.

use super::xml_json_abi::{slice_in, with_m20_state};
use super::{
    M20RuntimeState, OoHeapInstance, OoMethodEntryFn, RegisteredOoClass, SchemaNode, SchemaPayload,
    XmlParseSessionEntry,
};
use crate::{ActiveModuleFrame, with_c_abi_state};
use coblang_common::{CoblangError, CodepageId, Result};
use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode};
use coblang_diag::codepage::{UnmappedCodepagePolicy, decode_codepage_to_utf8};
use coblang_intrinsics::strings::{CurrencyCasePolicy, str_numval, str_numval_c};
use coblang_pic::{
    DecimalPointKind as IntrDecPoint, MoveSource, de_edit_to_decimal, execute_move,
    store_decimal_to_field,
};
use coblang_rt_core::with_global_runtime;
use coblang_xml_json::cobol_runtime::{
    CobolXmlPostAction, CobolXmlStreamMode, CobolXmlStreamParser,
};
use coblang_xml_json::{
    CobolFieldName, FieldAssignState, ParseTargetKind, ParseTargetNode, ValueCategory,
    XMLSS_ERR_UNEXPECTED_ELEMENT,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;

/// Builds a mutable [`ParseTargetNode`] hierarchy mirroring `schema`.
///
/// # Arguments
///
/// * `schema` - Decoded record schema node.
/// * `odo_map` - Dynamic `OCCURS DEPENDING ON` counts.
/// * `is_root` - `true` for the top-level root node.
pub(super) fn build_parse_target_node(
    schema: &SchemaNode,
    odo_map: &BTreeMap<u32, usize>,
    is_root: bool,
) -> Option<ParseTargetNode> {
    let safe_name = if schema.raw_name.is_empty() {
        String::from("FILLER")
    } else {
        schema.raw_name.clone()
    };
    let cf = CobolFieldName::try_new(&safe_name).ok()?;
    if !is_root && schema.max_occurs > 0 {
        let cap = schema
            .odo_id
            .and_then(|id| odo_map.get(&id).copied())
            .unwrap_or(schema.max_occurs)
            .min(schema.max_occurs);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(build_single_parse_target(cf.clone(), schema, odo_map)?);
        }
        return Some(ParseTargetNode::table(cf, slots));
    }
    build_single_parse_target(cf, schema, odo_map)
}

/// Builds a single scalar or group [`ParseTargetNode`].
///
/// # Arguments
///
/// * `cf` - Validated [`CobolFieldName`].
/// * `schema` - Decoded record schema node.
/// * `odo_map` - Dynamic `OCCURS DEPENDING ON` counts.
pub(super) fn build_single_parse_target(
    cf: CobolFieldName,
    schema: &SchemaNode,
    odo_map: &BTreeMap<u32, usize>,
) -> Option<ParseTargetNode> {
    match &schema.payload {
        SchemaPayload::Elementary { cat_tag, .. } => {
            let vcat = if *cat_tag == 2 {
                ValueCategory::Numeric
            } else {
                ValueCategory::Alphanumeric
            };
            Some(ParseTargetNode::elementary(
                cf,
                vcat,
                String::new(),
                Some(schema.elem_len),
            ))
        }
        SchemaPayload::Group(children) => {
            let mut sub = Vec::with_capacity(children.len());
            for ch in children {
                sub.push(build_parse_target_node(ch, odo_map, false)?);
            }
            Some(ParseTargetNode::group(cf, sub))
        }
    }
}

/// Writes populated [`ParseTargetNode`] leaves back into `record_bytes` via `coblang_pic::execute_move`.
///
/// # Arguments
///
/// * `schema` - Decoded record schema node.
/// * `target` - Populated [`ParseTargetNode`].
/// * `record_bytes` - Mutable destination COBOL record bytes.
/// * `base_off` - Parent byte offset within `record_bytes`.
/// * `is_root` - `true` for the top-level root node.
pub(super) fn apply_parsed_target_to_record(
    schema: &SchemaNode,
    target: &ParseTargetNode,
    record_bytes: &mut [u8],
    base_off: usize,
    is_root: bool,
) {
    let start = if is_root {
        0
    } else {
        base_off.saturating_add(schema.rel_offset)
    };
    match (&schema.payload, &target.kind) {
        (_, ParseTargetKind::Table { elements, .. }) => {
            for (idx, slot) in elements.iter().enumerate() {
                let occ_off = start.saturating_add(idx.saturating_mul(schema.elem_len));
                apply_single_parsed_target(schema, slot, record_bytes, occ_off);
            }
        }
        _ => apply_single_parsed_target(schema, target, record_bytes, start),
    }
}

/// Writes a single scalar or group [`ParseTargetNode`] into `record_bytes` at `start`.
///
/// # Arguments
///
/// * `schema` - Decoded record schema node.
/// * `target` - Populated [`ParseTargetNode`].
/// * `record_bytes` - Mutable destination COBOL record bytes.
/// * `start` - Starting byte offset of this occurrence.
#[doc(hidden)]
pub fn apply_single_parsed_target(
    schema: &SchemaNode,
    target: &ParseTargetNode,
    record_bytes: &mut [u8],
    start: usize,
) {
    match (&schema.payload, &target.kind) {
        (
            SchemaPayload::Elementary { cat_tag, desc },
            ParseTargetKind::Elementary {
                value, assigned, ..
            },
        ) => {
            if *assigned != FieldAssignState::Assigned {
                return;
            }
            let end = start.saturating_add(schema.elem_len);
            let Some(dst_slice) = record_bytes.get_mut(start..end) else {
                return;
            };
            if *cat_tag == 2 {
                if let Ok(dec) = de_edit_to_decimal(value.as_bytes(), b'.', desc.currency_symbol) {
                    let _ignored = store_decimal_to_field(
                        &dec,
                        dst_slice,
                        desc,
                        RoundingMode::Truncation,
                        HighOrderPolicy::ModuloTruncate,
                    );
                }
            } else {
                let src = MoveSource::AlphanumericLiteral(value.as_bytes());
                let _ignored = execute_move(src, dst_slice, desc);
            }
        }
        (
            SchemaPayload::Group(s_children),
            ParseTargetKind::Group {
                children: t_children,
            },
        ) => {
            for (sc, tc) in s_children.iter().zip(t_children.iter()) {
                apply_parsed_target_to_record(sc, tc, record_bytes, start, false);
            }
        }
        _ => {}
    }
}

/// Opens a new streaming `XML PARSE` session, returning its `session_id` (`>= 1`).
///
/// # Arguments
/// * `file_ptr` - Source filename UTF-8 bytes.
/// * `file_len` - Source filename byte length.
/// * `line_no` - 1-based source line of `XML PARSE`.
/// * `mode` - `0` = `Xmlss`, `1` = `Compat`.
///
/// # Safety
/// `file_ptr` must reference `file_len` readable bytes when `file_len > 0`.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_xml_parse_begin` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_xml_parse_begin(
    file_ptr: *const u8,
    file_len: i64,
    line_no: i32,
    mode: i32,
) -> i32 {
    // SAFETY: Caller guarantees valid filename slice.
    let fbytes = unsafe { slice_in(file_ptr, file_len) };
    let fname = String::from_utf8_lossy(fbytes).into_owned();
    let smode = if mode == 1 {
        CobolXmlStreamMode::Compat
    } else {
        CobolXmlStreamMode::Xmlss
    };
    let line_u32 = u32::try_from(line_no.max(1)).unwrap_or(1);
    with_m20_state(|st| {
        st.next_session_id = st.next_session_id.wrapping_add(1).max(1);
        let sid = st.next_session_id;
        st.xml_sessions.insert(
            sid,
            XmlParseSessionEntry {
                parser: CobolXmlStreamParser::new(fname, line_u32, smode),
                encoding_ccsid: None,
            },
        );
        sid
    })
}

/// Configures `WITH ENCODING` CCSID transcoding and `VALIDATING WITH` DTD/XSD schema validation on `session_id`.
///
/// # Arguments
/// * `session_id` - Session handle returned by [`coblang_rt_m20_xml_parse_begin`].
/// * `ccsid` - Numeric CCSID (`<= 0` when `WITH ENCODING` is omitted).
/// * `schema_kind` - `0` = none, `1` = in-memory schema text, `2` = external schema file or `DDname`.
/// * `schema_ptr` - Schema buffer or path byte pointer.
/// * `schema_len` - Schema buffer or path byte length.
///
/// # Safety
/// `schema_ptr` must reference `schema_len` readable bytes when `schema_len > 0`.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_xml_parse_validated` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_xml_parse_validated(
    session_id: i32,
    ccsid: i32,
    schema_kind: i32,
    schema_ptr: *const u8,
    schema_len: i64,
) {
    // SAFETY: Caller guarantees valid schema slice when `schema_len > 0`.
    let raw_bytes = unsafe { slice_in(schema_ptr, schema_len) };
    let loaded_external = if schema_kind == 2 {
        let raw_ref = String::from_utf8_lossy(raw_bytes).trim().to_owned();
        Some((raw_ref.clone(), load_external_xml_schema(&raw_ref)))
    } else {
        None
    };
    with_m20_state(|st| {
        let Some(entry) = st.xml_sessions.get_mut(&session_id) else {
            return;
        };
        if let Ok(code) = u32::try_from(ccsid)
            && code > 0
        {
            entry.encoding_ccsid = Some(code);
        }
        if let Some((label, res)) = loaded_external {
            match res {
                Ok(text) => entry.parser.attach_schema_text(&text, &label),
                Err(err) => entry.parser.push_validation_exception(
                    XMLSS_ERR_UNEXPECTED_ELEMENT.raw(),
                    &err.to_string(),
                ),
            }
        } else if schema_kind == 1 {
            let text = String::from_utf8_lossy(raw_bytes);
            entry.parser.attach_schema_text(&text, "<in-memory-schema>");
        }
    });
}

/// Loads an external XSD or DTD schema file by path, `MemoryVfs` entry, or environment `DDname`.
///
/// # Arguments
/// * `raw_ref` - Trimmed external file path or `SPECIAL-NAMES. XML-SCHEMA` target name.
///
/// # Errors
/// Returns [`CoblangError::XmlSchemaValidation`] if `raw_ref` is empty or cannot be read.
pub(super) fn load_external_xml_schema(raw_ref: &str) -> Result<String> {
    if raw_ref.is_empty() {
        return Err(CoblangError::XmlSchemaValidation {
            schema_label: String::from("<empty>"),
            line: coblang_common::LineNumber::ONE,
            reason: String::from("empty VALIDATING WITH FILE schema path"),
        });
    }
    let resolved = with_global_runtime(|rt| rt.lookup_env(raw_ref))
        .or_else(|| crate::rt_pal::rt_env_var(raw_ref))
        .or_else(|| {
            let dd_key = format!("DD_{raw_ref}");
            with_global_runtime(|rt| rt.lookup_env(&dd_key))
                .or_else(|| crate::rt_pal::rt_env_var(&dd_key))
        })
        .unwrap_or_else(|| raw_ref.to_owned());
    crate::rt_pal::rt_fs_read_to_string(std::path::Path::new(&resolved)).map_err(|e| {
        CoblangError::XmlSchemaValidation {
            schema_label: resolved.clone(),
            line: coblang_common::LineNumber::ONE,
            reason: format!("failed to read XML schema file `{resolved}`: {e}"),
        }
    })
}

/// Feeds an input segment into `session_id`.
///
/// # Arguments
/// * `session_id` - Session handle returned by [`coblang_rt_m20_xml_parse_begin`].
/// * `src_ptr` - Input segment byte pointer.
/// * `src_len` - Input segment byte length.
///
/// # Safety
/// `src_ptr` must reference `src_len` readable bytes when `src_len > 0`.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_xml_parse_feed` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_xml_parse_feed(
    session_id: i32,
    src_ptr: *const u8,
    src_len: i64,
) {
    // SAFETY: Caller guarantees valid input segment slice.
    let chunk = unsafe { slice_in(src_ptr, src_len) };
    with_m20_state(|st| {
        if let Some(entry) = st.xml_sessions.get_mut(&session_id) {
            if let Some(ccsid) = entry.encoding_ccsid
                && ccsid != 1208
            {
                let Some(cp) = CodepageId::from_ccsid(ccsid) else {
                    entry.parser.push_validation_exception(
                        0x0018_6006,
                        &format!("unsupported XML PARSE WITH ENCODING CCSID {ccsid}"),
                    );
                    return;
                };
                match decode_codepage_to_utf8(cp, chunk, UnmappedCodepagePolicy::StrictError) {
                    Ok(utf8) => entry.parser.feed_segment(utf8.as_bytes()),
                    Err(err) => entry
                        .parser
                        .push_validation_exception(0x0018_6006, &err.to_string()),
                }
            } else {
                entry.parser.feed_segment(chunk);
            }
        }
    });
}

/// Polls the next event for `session_id`, populating all `XML-*` special registers.
///
/// Returns `1` when an event is ready for `PROCESSING PROCEDURE`, or `0` when complete.
///
/// # Arguments
/// * `session_id` - Active `XML PARSE` session handle.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_xml_parse_next` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_xml_parse_next(session_id: i32) -> i32 {
    let mut stderr_msg: Option<String> = None;
    let ready = with_m20_state(|st| {
        let ev = st
            .xml_sessions
            .get_mut(&session_id)
            .and_then(|e| e.parser.next_event());
        let Some(ev) = ev else {
            return 0;
        };
        stderr_msg = ev.stderr_warning;
        st.set_xml_event(ev.event_name);
        M20RuntimeState::set_i32_reg(&mut st.fixed.xml_code, ev.xml_code);
        M20RuntimeState::set_i32_reg(&mut st.fixed.xml_info, ev.xml_information);
        M20RuntimeState::set_text_pair(&mut st.xml_text, &mut st.xml_ntext, &ev.xml_text);
        M20RuntimeState::set_text_pair(&mut st.xml_ns, &mut st.xml_nns, &ev.xml_namespace);
        M20RuntimeState::set_text_pair(&mut st.xml_pfx, &mut st.xml_npfx, &ev.xml_namespace_prefix);
        1
    });
    if let Some(msg) = stderr_msg {
        let mut err = crate::cob_lifecycle_abi::HostStderrWriter;
        let _ignored = writeln!(err, "{msg}");
        let _ignored = err.flush();
    }
    ready
}

/// Evaluates `XML-CODE` after the COBOL `PROCESSING PROCEDURE` finishes an event.
///
/// Returns `0` (`Finished`), `1` (`Continue`), or `2` (`NeedMoreInput` when `XML-CODE == 1` on `END-OF-INPUT`).
///
/// # Arguments
/// * `session_id` - Active `XML PARSE` session handle.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_xml_parse_after` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_xml_parse_after(session_id: i32) -> i32 {
    with_m20_state(|st| {
        let cur_code = M20RuntimeState::get_i32_reg(*st.fixed.xml_code);
        let Some(entry) = st.xml_sessions.get_mut(&session_id) else {
            return 0;
        };
        match entry.parser.after_handler(cur_code) {
            CobolXmlPostAction::Finished => 0,
            CobolXmlPostAction::Continue => 1,
            CobolXmlPostAction::NeedMoreInput => {
                M20RuntimeState::set_i32_reg(&mut st.fixed.xml_code, 0);
                2
            }
        }
    })
}

/// Finalizes and removes `session_id`, returning `1` if `ON EXCEPTION` should execute else `0`.
///
/// # Arguments
/// * `session_id` - Active `XML PARSE` session handle.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_xml_parse_end` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_xml_parse_end(session_id: i32) -> i32 {
    with_m20_state(|st| {
        let Some(entry) = st.xml_sessions.remove(&session_id) else {
            return 0;
        };
        if entry.parser.clear_event_on_exit() {
            st.set_xml_event("");
        }
        M20RuntimeState::set_i32_reg(&mut st.fixed.xml_info, 0);
        M20RuntimeState::set_text_pair(&mut st.xml_text, &mut st.xml_ntext, "");
        M20RuntimeState::set_text_pair(&mut st.xml_ns, &mut st.xml_nns, "");
        M20RuntimeState::set_text_pair(&mut st.xml_pfx, &mut st.xml_npfx, "");
        i32::from(entry.parser.had_exception())
    })
}

/// Registers an OO COBOL class metadata record in the run-unit vtable registry.
///
/// # Arguments
/// * `cls_ptr` - External class name UTF-8 bytes.
/// * `cls_len` - External class name byte length.
/// * `parents_ptr` - NUL-separated immediate parent external names.
/// * `parents_len` - Parent list byte length.
/// * `init_ptr` - Initial instance storage template bytes.
/// * `init_len` - Initial instance storage byte length.
///
/// # Safety
/// Non-null pointers with positive lengths must reference readable memory.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_reg_class` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_oo_reg_class(
    cls_ptr: *const u8,
    cls_len: i64,
    parents_ptr: *const u8,
    parents_len: i64,
    init_ptr: *const u8,
    init_len: i64,
) {
    // SAFETY: Caller guarantees valid slices.
    let cls_key =
        String::from_utf8_lossy(unsafe { slice_in(cls_ptr, cls_len) }).to_ascii_uppercase();
    // SAFETY: Caller guarantees valid slices.
    let p_raw = unsafe { slice_in(parents_ptr, parents_len) };
    let parents: Vec<String> = p_raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_ascii_uppercase())
        .collect();
    // SAFETY: Caller guarantees valid slices.
    let init_template = unsafe { slice_in(init_ptr, init_len) }.to_vec();
    with_m20_state(|st| {
        let entry = st
            .oo_classes
            .entry(cls_key)
            .or_insert_with(|| RegisteredOoClass {
                parents: Vec::new(),
                init_template: Vec::new(),
                methods: BTreeMap::new(),
            });
        entry.parents = parents;
        entry.init_template = init_template;
    });
}

/// Registers a compiled OO method entrypoint on `cls_ptr`.
///
/// # Arguments
/// * `cls_ptr` - External class name UTF-8 bytes.
/// * `cls_len` - External class name byte length.
/// * `comp` - `0` = `Factory`, `1` = `Object`.
/// * `meth_ptr` - External method name UTF-8 bytes.
/// * `meth_len` - External method name byte length.
/// * `fn_ptr` - Compiled `extern "C" fn() -> i32` function pointer (nullable).
///
/// # Safety
/// String slices must be readable and `fn_ptr`, when non-null, must be a valid `extern "C" fn() -> i32` pointer.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_reg_method` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_oo_reg_method(
    cls_ptr: *const u8,
    cls_len: i64,
    comp: i32,
    meth_ptr: *const u8,
    meth_len: i64,
    fn_ptr: Option<OoMethodEntryFn>,
) {
    let Some(entry_fn) = fn_ptr else {
        return;
    };
    // SAFETY: Caller guarantees valid slices.
    let cls_key =
        String::from_utf8_lossy(unsafe { slice_in(cls_ptr, cls_len) }).to_ascii_uppercase();
    // SAFETY: Caller guarantees valid slices.
    let meth_key =
        String::from_utf8_lossy(unsafe { slice_in(meth_ptr, meth_len) }).to_ascii_uppercase();
    with_m20_state(|st| {
        let entry = st
            .oo_classes
            .entry(cls_key)
            .or_insert_with(|| RegisteredOoClass {
                parents: Vec::new(),
                init_template: Vec::new(),
                methods: BTreeMap::new(),
            });
        entry.methods.insert((comp, meth_key), entry_fn);
    });
}

/// Returns the active 64-bit `SELF` object/factory handle (`0` when outside a method).
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_self_handle` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_oo_self_handle() -> i64 {
    with_m20_state(|st| st.oo_self_stack.last().map_or(0, |&(h, _)| h))
}

/// Returns the active `SELF` instance `WORKING-STORAGE` data pointer.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_self_data_ptr` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_oo_self_data_ptr() -> *mut u8 {
    with_m20_state(|st| {
        st.oo_self_stack
            .last()
            .map_or(core::ptr::null_mut(), |&(_, p)| p as *mut u8)
    })
}

/// Begins staging arguments and optional `RETURNING` buffer for an OO `INVOKE`.
///
/// # Arguments
/// * `ret_ptr` - Optional `RETURNING` destination pointer (`null` if omitted).
/// * `ret_len` - `RETURNING` byte length.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_begin_invoke` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_oo_begin_invoke(ret_ptr: *mut u8, ret_len: i64) {
    let ret_opt = if !ret_ptr.is_null() && ret_len > 0 {
        Some((ret_ptr as usize, usize::try_from(ret_len).unwrap_or(0)))
    } else {
        None
    };
    with_m20_state(|st| {
        st.oo_staged_args.clear();
        st.oo_staged_ret = ret_opt;
    });
}

/// Appends one `USING` argument `(ptr, len)` (or `(null, 0)` for `OMITTED`) to the staged `INVOKE`.
///
/// # Arguments
/// * `arg_ptr` - Argument storage pointer (`null` when `OMITTED`).
/// * `arg_len` - Argument byte length.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_push_arg` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_oo_push_arg(arg_ptr: *mut u8, arg_len: i64) {
    let p = if arg_ptr.is_null() {
        0_usize
    } else {
        arg_ptr as usize
    };
    let l = usize::try_from(arg_len.max(0)).unwrap_or(0);
    with_m20_state(|st| st.oo_staged_args.push((p, l)));
}

/// Dispatches an OO COBOL `INVOKE` or inline `::` method call (`new`, factory, instance, or `SUPER`).
///
/// # Arguments
/// * `recv_kind` - `0` = `FactoryClass`, `1` = `ObjectHandle`, `2` = `Super`.
/// * `recv_handle` - 64-bit object/factory handle when `recv_kind == 1`.
/// * `cls_ptr` - Target/super external class name UTF-8 bytes.
/// * `cls_len` - Target/super class name byte length.
/// * `meth_ptr` - Method name UTF-8 bytes.
/// * `meth_len` - Method name byte length.
///
/// # Safety
/// All staged argument/return pointers and registered method entrypoints must be valid.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_oo_invoke` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_oo_invoke(
    recv_kind: i32,
    recv_handle: i64,
    cls_ptr: *const u8,
    cls_len: i64,
    meth_ptr: *const u8,
    meth_len: i64,
) -> i32 {
    // SAFETY: Caller guarantees valid slices.
    let cls_upper = String::from_utf8_lossy(unsafe { slice_in(cls_ptr, cls_len) })
        .trim()
        .to_ascii_uppercase();
    // SAFETY: Caller guarantees valid slices.
    let meth_upper = String::from_utf8_lossy(unsafe { slice_in(meth_ptr, meth_len) })
        .trim()
        .to_ascii_uppercase();

    if recv_kind == -1 {
        return with_m20_state(|st| {
            let h = if recv_handle != 0 {
                recv_handle
            } else {
                i64::from_ne_bytes(*st.fixed.exception_object)
            };
            let matched = st.oo_instances.get(&h).is_some_and(|inst| {
                is_oo_instance_of_type(&st.oo_classes, &inst.class_ext, &cls_upper)
            });
            i32::from(matched)
        });
    }

    let (args, ret_opt, dispatch_info) = with_m20_state(|st| {
        let args = std::mem::take(&mut st.oo_staged_args);
        let ret_opt = st.oo_staged_ret.take();
        let info =
            resolve_oo_dispatch(st, recv_kind, recv_handle, &cls_upper, &meth_upper, ret_opt);
        (args, ret_opt, info)
    });

    let Some((callee_opt, self_handle, self_data_ptr)) = dispatch_info else {
        return 0;
    };
    let Some(callee) = callee_opt else {
        return 0;
    };

    let mut scratch_ret = vec![0_u8; 256];
    let fallback_ret = (scratch_ret.as_mut_ptr() as usize, scratch_ret.len());
    let (ret_p, ret_l) = ret_opt.unwrap_or(fallback_ret);
    let mut param_ptrs: Vec<usize> = args.iter().map(|&(p, _)| p).collect();
    let mut param_sizes: Vec<usize> = args.iter().map(|&(_, l)| l).collect();
    param_ptrs.push(ret_p);
    param_sizes.push(ret_l);

    with_m20_state(|st| st.oo_self_stack.push((self_handle, self_data_ptr)));
    with_c_abi_state(|cst| {
        cst.module_stack.push(ActiveModuleFrame {
            module_name: meth_upper,
            param_ptrs,
            param_sizes,
            ..ActiveModuleFrame::default()
        });
    });

    let rc = callee();

    with_c_abi_state(|cst| {
        let _ignored = cst.module_stack.pop();
    });
    with_m20_state(|st| {
        let _ignored = st.oo_self_stack.pop();
    });
    rc
}

/// Writes `h` into a `1..=8`-byte `OBJECT REFERENCE` buffer `out` in target-native byte order.
///
/// # Arguments
///
/// * `out` - Destination `OBJECT REFERENCE` byte slice (`len <= 8`).
/// * `h` - Positive 64-bit object or factory handle.
/// * `target_is_be` - `true` when compiled for a big-endian target architecture.
#[doc(hidden)]
pub fn encode_native_oo_handle(out: &mut [u8], h: i64, target_is_be: bool) {
    if target_is_be {
        let be = h.to_be_bytes();
        let start = 8_usize.saturating_sub(out.len());
        for (dst, &src) in out.iter_mut().zip(be.get(start..).unwrap_or(&[])) {
            *dst = src;
        }
    } else {
        let le = h.to_le_bytes();
        for (dst, &src) in out.iter_mut().zip(&le) {
            *dst = src;
        }
    }
}

/// Resolves `(callee_opt, self_handle, self_data_ptr)` or handles `"NEW"` instance allocation.
///
/// # Arguments
///
/// * `st` - Mutable [`M20RuntimeState`].
/// * `recv_kind` - Receiver kind (`0=Factory, 1=ObjectRef, 2=Super`).
/// * `recv_handle` - Object reference handle (`recv_kind == 1`).
/// * `cls_upper` - Uppercase external class name.
/// * `meth_upper` - Uppercase method name.
/// * `ret_opt` - Optional `(ret_ptr, ret_len)` buffer for `"NEW"`.
#[expect(
    unsafe_code,
    reason = "Writes newly allocated 8-byte object handle into validated `RETURNING` buffer."
)]
pub(super) fn resolve_oo_dispatch(
    st: &mut M20RuntimeState,
    recv_kind: i32,
    recv_handle: i64,
    cls_upper: &str,
    meth_upper: &str,
    ret_opt: Option<(usize, usize)>,
) -> Option<(Option<OoMethodEntryFn>, i64, usize)> {
    if recv_kind == 0 {
        if meth_upper == "NEW" {
            let tmpl = st.oo_classes.get(cls_upper).map_or_else(
                || vec![0_u8; 8],
                |c| {
                    if c.init_template.is_empty() {
                        vec![0_u8; 8]
                    } else {
                        c.init_template.clone()
                    }
                },
            );
            st.next_oo_handle = st.next_oo_handle.wrapping_add(1).max(1);
            let h = st.next_oo_handle;
            st.oo_instances.insert(
                h,
                OoHeapInstance {
                    class_ext: cls_upper.to_owned(),
                    comp: 1,
                    storage: tmpl.into_boxed_slice(),
                },
            );
            if let Some((rp, rl)) = ret_opt {
                let copy_len = rl.min(8);
                // SAFETY: Validated non-null `rp` with `copy_len <= rl` writable bytes.
                let out = unsafe { core::slice::from_raw_parts_mut(rp as *mut u8, copy_len) };
                encode_native_oo_handle(out, h, cfg!(target_endian = "big"));
            }
            return Some((None, h, 0));
        }
        if meth_upper == "FACTORY-OBJECT" {
            let fac_h = ensure_factory_singleton(st, cls_upper);
            if let Some((rp, rl)) = ret_opt {
                let copy_len = rl.min(8);
                // SAFETY: Validated non-null `rp` with `copy_len <= rl` writable bytes.
                let out = unsafe { core::slice::from_raw_parts_mut(rp as *mut u8, copy_len) };
                encode_native_oo_handle(out, fac_h, cfg!(target_endian = "big"));
            }
            return Some((None, fac_h, 0));
        }
        let fac_h = ensure_factory_singleton(st, cls_upper);
        let callee = lookup_vtable_fn(&st.oo_classes, cls_upper, 0, meth_upper)?;
        return Some((Some(callee), fac_h, 0));
    }

    if recv_kind == 2 {
        let &(cur_h, cur_ptr) = st.oo_self_stack.last()?;
        let comp = st.oo_instances.get(&cur_h).map_or(1, |i| i.comp);
        let callee = lookup_vtable_fn(&st.oo_classes, cls_upper, comp, meth_upper)?;
        return Some((Some(callee), cur_h, cur_ptr));
    }

    let inst = st.oo_instances.get_mut(&recv_handle)?;
    let inst_cls = inst.class_ext.clone();
    let inst_comp = inst.comp;
    let data_ptr = inst.storage.as_mut_ptr() as usize;
    let callee = lookup_vtable_fn(&st.oo_classes, &inst_cls, inst_comp, meth_upper)
        .or_else(|| lookup_vtable_fn(&st.oo_classes, &inst_cls, 0, meth_upper))?;
    Some((Some(callee), recv_handle, data_ptr))
}

/// Ensures a singleton handle exists for factory receiver `cls_upper`.
///
/// # Arguments
///
/// * `st` - Mutable [`M20RuntimeState`].
/// * `cls_upper` - Uppercase external class name.
pub(super) fn ensure_factory_singleton(st: &mut M20RuntimeState, cls_upper: &str) -> i64 {
    if let Some(&h) = st.oo_factory_handles.get(cls_upper) {
        return h;
    }
    st.next_oo_handle = st.next_oo_handle.wrapping_add(1).max(1);
    let h = st.next_oo_handle;
    st.oo_instances.insert(
        h,
        OoHeapInstance {
            class_ext: cls_upper.to_owned(),
            comp: 0,
            storage: vec![0_u8; 8].into_boxed_slice(),
        },
    );
    st.oo_factory_handles.insert(cls_upper.to_owned(), h);
    h
}

/// Walks `cls_upper` and its `parents` in `oo_classes` to find `(comp, meth_upper)`.
///
/// # Arguments
///
/// * `classes` - Registered OO class map.
/// * `cls_upper` - Starting uppercase class name.
/// * `comp` - Compartment (`0=Factory, 1=Object`).
/// * `meth_upper` - Uppercase method name.
pub(super) fn lookup_vtable_fn(
    classes: &BTreeMap<String, RegisteredOoClass>,
    cls_upper: &str,
    comp: i32,
    meth_upper: &str,
) -> Option<OoMethodEntryFn> {
    let mut visited = BTreeSet::new();
    lookup_vtable_rec(classes, cls_upper, comp, meth_upper, &mut visited)
}

/// Recursive helper for [`lookup_vtable_fn`].
///
/// # Arguments
///
/// * `classes` - Registered OO class map.
/// * `cls_upper` - Current uppercase class name.
/// * `comp` - Compartment (`0=Factory, 1=Object`).
/// * `meth_upper` - Uppercase method name.
/// * `visited` - Cycle-guard set of visited class names.
pub(super) fn lookup_vtable_rec(
    classes: &BTreeMap<String, RegisteredOoClass>,
    cls_upper: &str,
    comp: i32,
    meth_upper: &str,
    visited: &mut BTreeSet<String>,
) -> Option<OoMethodEntryFn> {
    if !visited.insert(cls_upper.to_owned()) {
        return None;
    }
    let cls = classes.get(cls_upper)?;
    if let Some(&entry_fn) = cls.methods.get(&(comp, meth_upper.to_owned())) {
        return Some(entry_fn);
    }
    for parent in &cls.parents {
        if let Some(entry_fn) = lookup_vtable_rec(classes, parent, comp, meth_upper, visited) {
            return Some(entry_fn);
        }
    }
    None
}

/// Returns `true` when `actual_cls` equals `target_upper` or transitively inherits/implements `target_upper`.
///
/// # Arguments
///
/// * `classes` - Registered OO class hierarchy table.
/// * `actual_cls` - Uppercase external class name of the live instance.
/// * `target_upper` - Uppercase external class or interface name being tested.
pub(super) fn is_oo_instance_of_type(
    classes: &BTreeMap<String, RegisteredOoClass>,
    actual_cls: &str,
    target_upper: &str,
) -> bool {
    let mut stack = vec![actual_cls.to_owned()];
    let mut visited = BTreeSet::new();
    while let Some(cur) = stack.pop() {
        if cur == target_upper {
            return true;
        }
        if !visited.insert(cur.clone()) {
            continue;
        }
        if let Some(cls) = classes.get(&cur) {
            for p in &cls.parents {
                stack.push(p.clone());
            }
        }
    }
    false
}

/// Evaluates `NUMVAL` (`mode == 0`) or `NUMVAL-C` (`mode == 1`) on `(ptr, len)` and pushes onto `DecimalEvalStack`.
///
/// # Arguments
/// * `ptr` - Input string byte pointer.
/// * `len` - Input string byte length.
/// * `mode` - `0` = `NUMVAL`, `1` = `NUMVAL-C`.
///
/// # Safety
/// When `len > 0` and `!ptr.is_null()`, `ptr` must reference `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_dec_push_numval` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_dec_push_numval(
    ptr: *const u8,
    len: i64,
    mode: i32,
) -> i32 {
    // SAFETY: Caller guarantees valid slice.
    let raw = unsafe { slice_in(ptr, len) };
    let parsed = if mode == 1 {
        str_numval_c(
            raw,
            None,
            CurrencyCasePolicy::ExactCase,
            IntrDecPoint::Period,
        )
    } else {
        str_numval(raw, IntrDecPoint::Period)
    };
    let dec = parsed.unwrap_or(FixedDecimal::ZERO);
    let ascii = dec.to_string();
    let _ignored = with_global_runtime(|rt| rt.decimal_stack_mut().push_ascii(ascii.as_bytes()));
    0
}
