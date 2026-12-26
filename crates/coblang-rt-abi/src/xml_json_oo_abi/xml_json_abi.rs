//! Cohesive `xml_json_abi` submodule for `xml_json_oo_abi`.

use super::oo_runtime_abi::{apply_parsed_target_to_record, build_parse_target_node};
use super::{
    CommonGenRules, DynamicRegBuffer, EMPTY_SENTINEL, M20_REG_EXCEPTION_OBJECT, M20_REG_JSON_CODE,
    M20_REG_JSON_STATUS, M20_REG_MCS_STATUS, M20_REG_XML_CODE, M20_REG_XML_EVENT,
    M20_REG_XML_INFORMATION, M20_REG_XML_NAMESPACE, M20_REG_XML_NAMESPACE_PREFIX,
    M20_REG_XML_NNAMESPACE, M20_REG_XML_NNAMESPACE_PREFIX, M20_REG_XML_NTEXT, M20_REG_XML_TEXT,
    M20RuntimeState, PinnedFixedRegisters, PlanReader, SchemaNode, SchemaPayload,
    StagedCountTarget,
};
use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode};
use coblang_hir::HirType;
use coblang_pic::{MoveFieldDesc, decode_numeric_field, store_decimal_to_field};
use coblang_rt_core::desc_codec::decode_field_spec;
use coblang_xml_json::cobol_runtime::{
    CobolGenCategory, CobolGenNode, CobolGenNodeKind, CobolGenericSuppress, CobolJsonGenOptions,
    CobolSuppressMask, CobolXmlDeclMode, CobolXmlGenOptions, DecimalSepMode, JustifiedTrim,
    SuppressPlacementFilter, cobol_json_generate_into_buffer, cobol_xml_generate_into_buffer,
};
use coblang_xml_json::{
    CobolFieldName, JsonBooleanMapping, JsonDetailMode, JsonParseOptions, JsonStatus, NameMapping,
    NameOverride, SuppressCategoryFilter, XmlAttributeMode, XmlNodePlacement, json_parse,
};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

impl Default for PinnedFixedRegisters {
    /// Returns zero-initialized `XML-CODE`, `XML-INFORMATION`, `JSON-CODE`, `JSON-STATUS`, `EXCEPTION-OBJECT`, `MCS-STATUS`, and blank `XML-EVENT`.
    fn default() -> Self {
        Self {
            xml_code: Box::new(0_i32.to_ne_bytes()),
            xml_info: Box::new(0_i32.to_ne_bytes()),
            xml_event: Box::new([b' '; 30]),
            json_code: Box::new(0_i32.to_ne_bytes()),
            json_status: Box::new(0_i32.to_ne_bytes()),
            exception_object: Box::new([0_u8; 8]),
            mcs_status: Box::new(*b"00"),
        }
    }
}

impl DynamicRegBuffer {
    /// Replaces active contents with `bytes`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - New register byte payload.
    pub(super) fn set(&mut self, bytes: &[u8]) {
        let old = std::mem::replace(&mut self.active, bytes.to_vec().into_boxed_slice());
        if !old.is_empty() {
            self.retired.push(old);
        }
    }

    /// Returns a stable non-null pointer for the current contents.
    pub(super) fn as_ptr(&self) -> *mut u8 {
        if self.active.is_empty() {
            core::ptr::addr_of!(EMPTY_SENTINEL).cast_mut()
        } else {
            self.active.as_ptr().cast_mut()
        }
    }

    /// Returns the current active byte length.
    pub(super) const fn len(&self) -> usize {
        self.active.len()
    }
}

impl M20RuntimeState {
    /// Reads a 4-byte native `i32` register.
    ///
    /// # Arguments
    ///
    /// * `buf` - 4-byte native-endian register array.
    pub(super) const fn get_i32_reg(buf: [u8; 4]) -> i32 {
        i32::from_ne_bytes(buf)
    }

    /// Writes a 4-byte native `i32` register.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination 4-byte native-endian register array.
    /// * `val` - Signed 32-bit integer value to store.
    pub(super) const fn set_i32_reg(buf: &mut [u8; 4], val: i32) {
        *buf = val.to_ne_bytes();
    }

    /// Writes a space-padded 30-byte `XML-EVENT` string.
    ///
    /// # Arguments
    ///
    /// * `name` - Event name text (`"START-OF-ELEMENT"`, etc.).
    pub(super) fn set_xml_event(&mut self, name: &str) {
        self.fixed.xml_event.fill(b' ');
        for (d, &s) in self.fixed.xml_event.iter_mut().zip(name.as_bytes().iter()) {
            *d = s;
        }
    }

    /// Updates UTF-8 and UTF-16LE dynamic register pairs.
    ///
    /// # Arguments
    ///
    /// * `utf8_buf` - UTF-8 dynamic register buffer.
    /// * `utf16_buf` - UTF-16LE dynamic register buffer.
    /// * `s` - New text value.
    pub(super) fn set_text_pair(
        utf8_buf: &mut DynamicRegBuffer,
        utf16_buf: &mut DynamicRegBuffer,
        s: &str,
    ) {
        utf8_buf.set(s.as_bytes());
        let mut u16_bytes = Vec::with_capacity(s.len() * 2);
        for cu in s.encode_utf16() {
            u16_bytes.extend_from_slice(&cu.to_le_bytes());
        }
        utf16_buf.set(&u16_bytes);
    }
}

/// Returns the lazily initialized singleton [`M20RuntimeState`] mutex.
pub(super) fn m20_state_mutex() -> &'static Mutex<M20RuntimeState> {
    /// Lazily initialized M20 runtime state mutex.
    static STATE: OnceLock<Mutex<M20RuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(M20RuntimeState::default()))
}

/// Accesses the singleton [`M20RuntimeState`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`M20RuntimeState`].
pub(super) fn with_m20_state<R, F: FnOnce(&mut M20RuntimeState) -> R>(f: F) -> R {
    let mut guard = m20_state_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

/// Safely reads `(ptr, len)` into `&[u8]`.
///
/// # Arguments
///
/// * `ptr` - Raw byte pointer.
/// * `len` - Byte length (`<= 0` yields `&[]`).
///
/// # Safety
/// When `len > 0` and `!ptr.is_null()`, `ptr` must point to `len` readable bytes.
#[expect(
    unsafe_code,
    reason = "Delegates M20 C-ABI shared slice validation to `AbiReadSlice`."
)]
pub(super) unsafe fn slice_in<'a>(ptr: *const u8, len: i64) -> &'a [u8] {
    let Ok(n) = usize::try_from(len) else {
        return &[];
    };
    // SAFETY: Caller guarantees non-null `ptr` spans `n` readable bytes.
    unsafe { crate::field_abi::AbiReadSlice::from_raw(ptr, n, "coblang_rt_m20", "ptr") }
        .map_or(&[], crate::field_abi::AbiReadSlice::as_slice)
}

/// Safely reads `(ptr, len)` into `&mut [u8]`.
///
/// # Arguments
///
/// * `ptr` - Raw mutable byte pointer.
/// * `len` - Byte length (`<= 0` yields `&mut []`).
///
/// # Safety
/// When `len > 0` and `!ptr.is_null()`, `ptr` must point to `len` writable bytes.
#[expect(
    unsafe_code,
    reason = "Delegates M20 C-ABI mutable slice validation to `AbiWriteSlice`."
)]
pub(super) unsafe fn slice_out<'a>(ptr: *mut u8, len: i64) -> &'a mut [u8] {
    let Ok(n) = usize::try_from(len) else {
        return &mut [];
    };
    // SAFETY: Caller guarantees non-null `ptr` exclusively spans `n` writable bytes.
    unsafe { crate::field_abi::AbiWriteSlice::from_raw(ptr, n, "coblang_rt_m20", "ptr") }
        .map_or(&mut [], crate::field_abi::AbiWriteSlice::into_mut_slice)
}

/// Returns the non-null data pointer for an M20 `XML-*` / `JSON-*` special register.
///
/// # Arguments
/// * `reg_id` - One of `M20_REG_*` (`0..=10`).
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_reg_ptr` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_reg_ptr(reg_id: i32) -> *mut u8 {
    with_m20_state(|st| match reg_id {
        M20_REG_XML_CODE => st.fixed.xml_code.as_mut_ptr(),
        M20_REG_XML_INFORMATION => st.fixed.xml_info.as_mut_ptr(),
        M20_REG_XML_EVENT => st.fixed.xml_event.as_mut_ptr(),
        M20_REG_XML_TEXT => st.xml_text.as_ptr(),
        M20_REG_XML_NTEXT => st.xml_ntext.as_ptr(),
        M20_REG_XML_NAMESPACE => st.xml_ns.as_ptr(),
        M20_REG_XML_NNAMESPACE => st.xml_nns.as_ptr(),
        M20_REG_XML_NAMESPACE_PREFIX => st.xml_pfx.as_ptr(),
        M20_REG_XML_NNAMESPACE_PREFIX => st.xml_npfx.as_ptr(),
        M20_REG_JSON_CODE => st.fixed.json_code.as_mut_ptr(),
        M20_REG_JSON_STATUS => st.fixed.json_status.as_mut_ptr(),
        M20_REG_EXCEPTION_OBJECT => st.fixed.exception_object.as_mut_ptr(),
        M20_REG_MCS_STATUS => st.fixed.mcs_status.as_mut_ptr(),
        _ => core::ptr::addr_of!(EMPTY_SENTINEL).cast_mut(),
    })
}

/// Returns the active byte length of an M20 `XML-*` / `JSON-*` / `EXCEPTION-OBJECT` special register.
///
/// # Arguments
/// * `reg_id` - One of `M20_REG_*` (`0..=11`).
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_reg_len` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_reg_len(reg_id: i32) -> i64 {
    with_m20_state(|st| {
        let n = match reg_id {
            M20_REG_XML_CODE
            | M20_REG_XML_INFORMATION
            | M20_REG_JSON_CODE
            | M20_REG_JSON_STATUS => 4,
            M20_REG_EXCEPTION_OBJECT => 8,
            M20_REG_MCS_STATUS => 2,
            M20_REG_XML_EVENT => 30,
            M20_REG_XML_TEXT => st.xml_text.len(),
            M20_REG_XML_NTEXT => st.xml_ntext.len(),
            M20_REG_XML_NAMESPACE => st.xml_ns.len(),
            M20_REG_XML_NNAMESPACE => st.xml_nns.len(),
            M20_REG_XML_NAMESPACE_PREFIX => st.xml_pfx.len(),
            M20_REG_XML_NNAMESPACE_PREFIX => st.xml_npfx.len(),
            _ => 0,
        };
        i64::try_from(n).unwrap_or(0)
    })
}

/// Stages optional `NAMESPACE` and `NAMESPACE-PREFIX` operands for the next `XML GENERATE`.
///
/// # Arguments
/// * `ns_ptr` - `NAMESPACE` bytes pointer.
/// * `ns_len` - `NAMESPACE` byte length (`< 0` when clause omitted).
/// * `pfx_ptr` - `NAMESPACE-PREFIX` bytes pointer.
/// * `pfx_len` - `NAMESPACE-PREFIX` byte length (`< 0` when clause omitted).
///
/// # Safety
/// Non-negative lengths with non-null pointers must reference valid readable byte slices.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_set_ns` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_set_ns(
    ns_ptr: *const u8,
    ns_len: i64,
    pfx_ptr: *const u8,
    pfx_len: i64,
) {
    // SAFETY: Validated by caller per `# Safety`.
    let ns_opt = (ns_len >= 0).then(|| unsafe { slice_in(ns_ptr, ns_len) }.to_vec());
    // SAFETY: Validated by caller per `# Safety`.
    let pfx_opt = (pfx_len >= 0).then(|| unsafe { slice_in(pfx_ptr, pfx_len) }.to_vec());
    with_m20_state(|st| {
        st.staged_ns = ns_opt;
        st.staged_pfx = pfx_opt;
    });
}

/// Stages optional `COUNT IN` destination field for the next `XML GENERATE` or `JSON GENERATE`.
///
/// # Arguments
/// * `cnt_ptr` - Destination field pointer (`null` clears staged target).
/// * `cnt_len` - Destination field byte length.
/// * `desc_ptr` - Serialized `RuntimeFieldSpec` pointer.
/// * `desc_len` - Serialized `RuntimeFieldSpec` length.
///
/// # Safety
/// Non-null pointers with positive lengths must reference valid readable/writable buffers.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_set_count_dst` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_set_count_dst(
    cnt_ptr: *mut u8,
    cnt_len: i64,
    desc_ptr: *const u8,
    desc_len: i64,
) {
    if cnt_ptr.is_null() || cnt_len <= 0 {
        with_m20_state(|st| st.staged_count = None);
        return;
    }
    // SAFETY: Validated by caller per `# Safety`.
    let desc_bytes = unsafe { slice_in(desc_ptr, desc_len) };
    let Ok(spec) = decode_field_spec(desc_bytes) else {
        with_m20_state(|st| st.staged_count = None);
        return;
    };
    let len = usize::try_from(cnt_len).unwrap_or(0);
    with_m20_state(|st| {
        st.staged_count = Some(StagedCountTarget {
            ptr: cnt_ptr as usize,
            len,
            desc: spec.desc,
        });
    });
}

/// Records a runtime `OCCURS ... DEPENDING ON` count for `item_id` prior to `XML`/`JSON` execution.
///
/// # Arguments
/// * `item_id` - `DataItemId` (`u32` encoded as `i32`).
/// * `count_val` - Evaluated dynamic occurrence count.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_push_odo` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m20_push_odo(item_id: i32, count_val: i64) {
    if let Ok(uid) = u32::try_from(item_id) {
        let cnt = usize::try_from(count_val.max(0)).unwrap_or(0);
        with_m20_state(|st| {
            st.staged_odo.insert(uid, cnt);
        });
    }
}

impl<'a> PlanReader<'a> {
    /// Reads one `u8`.
    pub(super) fn u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    /// Reads little-endian `u16`.
    pub(super) fn u16(&mut self) -> Option<u16> {
        let b0 = self.u8()?;
        let b1 = self.u8()?;
        Some(u16::from_le_bytes([b0, b1]))
    }

    /// Reads little-endian `u32`.
    pub(super) fn u32(&mut self) -> Option<u32> {
        let b0 = self.u8()?;
        let b1 = self.u8()?;
        let b2 = self.u8()?;
        let b3 = self.u8()?;
        Some(u32::from_le_bytes([b0, b1, b2, b3]))
    }

    /// Reads little-endian `i32`.
    pub(super) fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.u32()?.to_le_bytes()))
    }

    /// Reads a length-prefixed UTF-8 string (`u16` length).
    pub(super) fn str16(&mut self) -> Option<String> {
        let len = usize::from(self.u16()?);
        let sub = self.buf.get(self.pos..self.pos + len)?;
        self.pos += len;
        Some(String::from_utf8_lossy(sub).into_owned())
    }

    /// Reads a length-prefixed byte slice (`u32` length).
    pub(super) fn bytes32(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        let sub = self.buf.get(self.pos..self.pos + len)?;
        self.pos += len;
        Some(sub)
    }

    /// Decodes a recursive [`SchemaNode`].
    pub(super) fn node(&mut self) -> Option<SchemaNode> {
        let field_id = self.u32()?;
        let raw_name = self.str16()?;
        let rel_offset = self.u32()? as usize;
        let elem_len = self.u32()? as usize;
        let max_occurs = self.u32()? as usize;
        let odo_raw = self.i32()?;
        let odo_id = u32::try_from(odo_raw).ok();
        let tag = self.u8()?;
        let payload = if tag == 0 {
            let cat_tag = self.u8()?;
            let spec_bytes = self.bytes32()?;
            let spec = decode_field_spec(spec_bytes).ok()?;
            SchemaPayload::Elementary {
                cat_tag,
                desc: spec.desc,
            }
        } else {
            let count = self.u32()? as usize;
            let mut children = Vec::with_capacity(count);
            for _ in 0..count {
                children.push(self.node()?);
            }
            SchemaPayload::Group(children)
        };
        Some(SchemaNode {
            field_id,
            raw_name,
            rel_offset,
            elem_len,
            max_occurs,
            odo_id,
            payload,
        })
    }
}

/// Materializes a [`CobolGenNode`] tree from live memory `record_bytes` + `schema`.
///
/// # Arguments
///
/// * `schema` - Decoded record schema node.
/// * `record_bytes` - Live COBOL record byte slice.
/// * `base_off` - Parent byte offset within `record_bytes`.
/// * `odo_map` - Dynamic `OCCURS DEPENDING ON` counts keyed by `DataItemId`.
/// * `bool_map` - Boolean literal mappings keyed by `field_id`.
/// * `is_root_ref` - `true` for the top-level root reference.
pub(super) fn materialize_gen_node(
    schema: &SchemaNode,
    record_bytes: &[u8],
    base_off: usize,
    odo_map: &BTreeMap<u32, usize>,
    bool_map: &BTreeMap<u32, String>,
    is_root_ref: bool,
) -> CobolGenNode {
    let start = if is_root_ref {
        0
    } else {
        base_off.saturating_add(schema.rel_offset)
    };
    if !is_root_ref && schema.max_occurs > 0 {
        let active = schema
            .odo_id
            .and_then(|id| odo_map.get(&id).copied())
            .unwrap_or(schema.max_occurs)
            .min(schema.max_occurs);
        let mut occurrences = Vec::with_capacity(active);
        for idx in 0..active {
            let occ_base = start.saturating_add(idx.saturating_mul(schema.elem_len));
            occurrences.push(materialize_single_occurrence(
                schema,
                record_bytes,
                occ_base,
                odo_map,
                bool_map,
            ));
        }
        return CobolGenNode {
            field_id: schema.field_id,
            raw_name: schema.raw_name.clone(),
            kind: CobolGenNodeKind::Table { occurrences },
        };
    }
    materialize_single_occurrence(schema, record_bytes, start, odo_map, bool_map)
}

/// Materializes a single scalar/occurrence of `schema` starting at `start`.
///
/// # Arguments
///
/// * `schema` - Decoded record schema node.
/// * `record_bytes` - Live COBOL record byte slice.
/// * `start` - Starting byte offset of this occurrence.
/// * `odo_map` - Dynamic `OCCURS DEPENDING ON` counts.
/// * `bool_map` - Boolean literal mappings keyed by `field_id`.
pub(super) fn materialize_single_occurrence(
    schema: &SchemaNode,
    record_bytes: &[u8],
    start: usize,
    odo_map: &BTreeMap<u32, usize>,
    bool_map: &BTreeMap<u32, String>,
) -> CobolGenNode {
    match &schema.payload {
        SchemaPayload::Elementary { cat_tag, desc } => {
            let end = start.saturating_add(schema.elem_len);
            let raw = record_bytes
                .get(start..end)
                .map_or_else(|| vec![b' '; schema.elem_len], <[u8]>::to_vec);
            if let Some(true_lit) = bool_map.get(&schema.field_id) {
                let text = String::from_utf8_lossy(&raw);
                let is_true = text.trim() == true_lit.trim();
                return CobolGenNode {
                    field_id: schema.field_id,
                    raw_name: schema.raw_name.clone(),
                    kind: CobolGenNodeKind::Elementary {
                        category: CobolGenCategory::Boolean,
                        formatted: String::from(if is_true { "true" } else { "false" }),
                        raw_bytes: raw,
                    },
                };
            }
            let (category, formatted) = decode_leaf_for_gen(*cat_tag, desc, &raw);
            CobolGenNode {
                field_id: schema.field_id,
                raw_name: schema.raw_name.clone(),
                kind: CobolGenNodeKind::Elementary {
                    category,
                    formatted,
                    raw_bytes: raw,
                },
            }
        }
        SchemaPayload::Group(children) => {
            let out_children = children
                .iter()
                .map(|ch| materialize_gen_node(ch, record_bytes, start, odo_map, bool_map, false))
                .collect();
            CobolGenNode {
                field_id: schema.field_id,
                raw_name: schema.raw_name.clone(),
                kind: CobolGenNodeKind::Group {
                    children: out_children,
                },
            }
        }
    }
}

/// Decodes a single elementary byte slice into `(CobolGenCategory, formatted_string)`.
///
/// # Arguments
///
/// * `cat_tag` - Wire category tag (`1=RightTrimAlpha, 2=Numeric, 3=NumericEdited`).
/// * `desc` - Decoded [`MoveFieldDesc`] of the elementary field.
/// * `raw` - Raw field byte slice.
pub(super) fn decode_leaf_for_gen(
    cat_tag: u8,
    desc: &MoveFieldDesc,
    raw: &[u8],
) -> (CobolGenCategory, String) {
    match cat_tag {
        1 => (
            CobolGenCategory::Alphanumeric(JustifiedTrim::Right),
            String::from_utf8_lossy(raw).into_owned(),
        ),
        2 => {
            if matches!(desc.ty, HirType::Index) {
                let idx_val = match raw.len() {
                    8 => {
                        let mut b = [0_u8; 8];
                        b.copy_from_slice(raw);
                        i64::from_ne_bytes(b)
                    }
                    4 => {
                        let mut b = [0_u8; 4];
                        b.copy_from_slice(raw);
                        i64::from(i32::from_ne_bytes(b))
                    }
                    _ => 0,
                };
                (CobolGenCategory::Numeric, idx_val.to_string())
            } else {
                let formatted = decode_numeric_field(raw, desc)
                    .map_or_else(|_| String::from("0"), |d| d.to_string());
                (CobolGenCategory::Numeric, formatted)
            }
        }
        3 => (
            CobolGenCategory::NumericEdited,
            String::from_utf8_lossy(raw).into_owned(),
        ),
        _ => (
            CobolGenCategory::Alphanumeric(JustifiedTrim::Standard),
            String::from_utf8_lossy(raw).into_owned(),
        ),
    }
}

/// Stores `count` into a staged `COUNT IN` field if present.
///
/// # Arguments
///
/// * `target` - Optional staged `COUNT IN` destination descriptor.
/// * `count` - Character/byte count to store.
#[doc(hidden)]
#[expect(
    unsafe_code,
    reason = "Writes `COUNT IN` value into validated COBOL destination pointer."
)]
pub fn write_staged_count(target: Option<StagedCountTarget>, count: usize) {
    let Some(t) = target else {
        return;
    };
    if t.ptr == 0 || t.len == 0 {
        return;
    }
    // SAFETY: `t.ptr` and `t.len` were validated in `coblang_rt_m20_set_count_dst`.
    let dst = unsafe { core::slice::from_raw_parts_mut(t.ptr as *mut u8, t.len) };
    let dec = FixedDecimal::from_i64(i64::try_from(count).unwrap_or(0));
    let _ignored = store_decimal_to_field(
        &dec,
        dst,
        &t.desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    );
}

/// Decodes common `(name_overrides, field_suppress, generic_suppress)` sections from `PlanReader`.
///
/// # Arguments
///
/// * `r` - Cursor over the binary M20 generation plan.
pub(super) fn decode_common_gen_rules(r: &mut PlanReader<'_>) -> Option<CommonGenRules> {
    let nm_cnt = r.u32()? as usize;
    let mut name_overrides = BTreeMap::new();
    for _ in 0..nm_cnt {
        let fid = r.u32()?;
        let kind = r.u8()?;
        let s = r.str16()?;
        let ov = if kind == 0 {
            NameOverride::Omitted
        } else {
            NameOverride::Rename(s)
        };
        name_overrides.insert(fid, ov);
    }
    let fs_cnt = r.u32()? as usize;
    let mut field_suppress = BTreeMap::new();
    for _ in 0..fs_cnt {
        let fid = r.u32()?;
        let mask = r.u8()?;
        // Later rule for the same `fid` overwrites earlier rule (`0003` Test 5!).
        field_suppress.insert(fid, CobolSuppressMask::from_bits(mask));
    }
    let gs_cnt = r.u32()? as usize;
    let mut generic_suppress = Vec::with_capacity(gs_cnt);
    for _ in 0..gs_cnt {
        let cat_b = r.u8()?;
        let plc_b = r.u8()?;
        let mask_b = r.u8()?;
        let category = match cat_b {
            1 => SuppressCategoryFilter::NumericOnly,
            2 => SuppressCategoryFilter::NonNumericOnly,
            _ => SuppressCategoryFilter::Any,
        };
        let placement = match plc_b {
            1 => SuppressPlacementFilter::ElementOnly,
            2 => SuppressPlacementFilter::AttributeOnly,
            3 => SuppressPlacementFilter::ContentOnly,
            _ => SuppressPlacementFilter::Any,
        };
        generic_suppress.push(CobolGenericSuppress {
            category,
            placement,
            mask: CobolSuppressMask::from_bits(mask_b),
        });
    }
    Some((name_overrides, field_suppress, generic_suppress))
}

/// Executes `XML GENERATE` into `(dst_ptr, dst_len)`, returning `1` on exception or `0` on success.
///
/// # Arguments
/// * `dst_ptr` - Destination XML buffer pointer.
/// * `dst_len` - Destination XML buffer byte length.
/// * `src_ptr` - Source COBOL item pointer.
/// * `plan_ptr` - Serialized `XML GENERATE` schema plan pointer.
/// * `plan_len` - Serialized schema plan byte length.
///
/// # Safety
/// All pointers must reference readable/writable memory matching their byte lengths.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_xml_gen` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_xml_gen(
    dst_ptr: *mut u8,
    dst_len: i64,
    src_ptr: *const u8,
    plan_ptr: *const u8,
    plan_len: i64,
) -> i32 {
    // SAFETY: Caller guarantees valid `plan_ptr` and `dst_ptr`.
    let plan = unsafe { slice_in(plan_ptr, plan_len) };
    // SAFETY: Caller guarantees valid `dst_ptr`.
    let dst = unsafe { slice_out(dst_ptr, dst_len) };
    let mut r = PlanReader { buf: plan, pos: 0 };
    let Some(flags) = r.u8() else {
        return 1;
    };
    let Some(src_total_len) = r.u32() else {
        return 1;
    };
    let Some((name_overrides, field_suppress, generic_suppress)) = decode_common_gen_rules(&mut r)
    else {
        return 1;
    };
    let Some(tp_cnt_u32) = r.u32() else {
        return 1;
    };
    let mut type_overrides = BTreeMap::new();
    for _ in 0..usize::try_from(tp_cnt_u32).unwrap_or(0) {
        let (Some(fid), Some(tk)) = (r.u32(), r.u8()) else {
            return 1;
        };
        let plc = match tk {
            0 => XmlNodePlacement::Attribute,
            2 => XmlNodePlacement::Content,
            _ => XmlNodePlacement::Element,
        };
        type_overrides.insert(fid, plc);
    }
    let Some(root_schema) = r.node() else {
        return 1;
    };
    // SAFETY: `src_ptr` points to `src_total_len` readable bytes of the source COBOL item.
    let src_bytes = unsafe { slice_in(src_ptr, i64::from(src_total_len)) };

    let (ns_raw, pfx_raw, count_target, odo_map) = with_m20_state(|st| {
        (
            st.staged_ns.take(),
            st.staged_pfx.take(),
            st.staged_count.take(),
            std::mem::take(&mut st.staged_odo),
        )
    });
    let empty_bools = BTreeMap::new();
    let root_node = materialize_gen_node(&root_schema, src_bytes, 0, &odo_map, &empty_bools, true);
    let opts = CobolXmlGenOptions {
        xml_decl: if (flags & 1) != 0 {
            CobolXmlDeclMode::IncludeLf
        } else {
            CobolXmlDeclMode::Omit
        },
        attr_mode: if (flags & 2) != 0 {
            XmlAttributeMode::WithAttributes
        } else {
            XmlAttributeMode::ElementsOnly
        },
        decimal_sep: if (flags & 4) != 0 {
            DecimalSepMode::Comma
        } else {
            DecimalSepMode::Period
        },
        namespace_raw: ns_raw,
        namespace_prefix_raw: pfx_raw,
        name_overrides,
        type_overrides,
        field_suppress,
        generic_suppress,
    };
    let res = cobol_xml_generate_into_buffer(&root_node, &opts, dst);
    with_m20_state(|st| {
        M20RuntimeState::set_i32_reg(&mut st.fixed.xml_code, res.xml_code.raw());
    });
    if res.full_count > 0 || res.xml_code.is_ok() {
        write_staged_count(count_target, res.full_count);
    }
    i32::from(!res.xml_code.is_ok())
}

/// Executes `JSON GENERATE` into `(dst_ptr, dst_len)`, returning `1` on exception or `0` on success.
///
/// # Arguments
/// * `dst_ptr` - Destination JSON buffer pointer.
/// * `dst_len` - Destination JSON buffer byte length.
/// * `src_ptr` - Source COBOL item pointer.
/// * `plan_ptr` - Serialized `JSON GENERATE` schema plan pointer.
/// * `plan_len` - Serialized schema plan byte length.
///
/// # Safety
/// All pointers must reference readable/writable memory matching their byte lengths.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_json_gen` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_json_gen(
    dst_ptr: *mut u8,
    dst_len: i64,
    src_ptr: *const u8,
    plan_ptr: *const u8,
    plan_len: i64,
) -> i32 {
    // SAFETY: Caller guarantees valid `plan_ptr` and `dst_ptr`.
    let plan = unsafe { slice_in(plan_ptr, plan_len) };
    // SAFETY: Caller guarantees valid `dst_ptr`.
    let dst = unsafe { slice_out(dst_ptr, dst_len) };
    let mut r = PlanReader { buf: plan, pos: 0 };
    let Some(flags) = r.u8() else {
        return 1;
    };
    let Some(src_total_len) = r.u32() else {
        return 1;
    };
    let Some((name_overrides, field_suppress, generic_suppress)) = decode_common_gen_rules(&mut r)
    else {
        return 1;
    };
    let Some(bf_cnt) = r.u32() else {
        return 1;
    };
    let mut bool_map = BTreeMap::new();
    for _ in 0..usize::try_from(bf_cnt).unwrap_or(0) {
        let (Some(fid), Some(lit)) = (r.u32(), r.str16()) else {
            return 1;
        };
        bool_map.insert(fid, lit);
    }
    let Some(root_schema) = r.node() else {
        return 1;
    };
    // SAFETY: `src_ptr` points to `src_total_len` readable bytes.
    let src_bytes = unsafe { slice_in(src_ptr, i64::from(src_total_len)) };
    let (count_target, odo_map) =
        with_m20_state(|st| (st.staged_count.take(), std::mem::take(&mut st.staged_odo)));
    let root_node = materialize_gen_node(&root_schema, src_bytes, 0, &odo_map, &bool_map, true);
    let opts = CobolJsonGenOptions {
        decimal_sep: if (flags & 1) != 0 {
            DecimalSepMode::Comma
        } else {
            DecimalSepMode::Period
        },
        name_overrides,
        field_suppress,
        generic_suppress,
    };
    let res = cobol_json_generate_into_buffer(&root_node, &opts, dst);
    with_m20_state(|st| {
        M20RuntimeState::set_i32_reg(&mut st.fixed.json_code, res.json_code.raw());
    });
    write_staged_count(count_target, res.full_count);
    i32::from(!res.json_code.is_ok())
}

/// Executes `JSON PARSE` from `(src_ptr, src_len)` into `dst_ptr`, returning `1` on exception else `0`.
///
/// # Arguments
/// * `src_ptr` - Input JSON text pointer.
/// * `src_len` - Input JSON text byte length.
/// * `dst_ptr` - Target COBOL record pointer.
/// * `plan_ptr` - Serialized `JSON PARSE` schema plan pointer.
/// * `plan_len` - Serialized schema plan byte length.
///
/// # Safety
/// All pointers must reference readable/writable memory matching their byte lengths.
#[expect(
    unsafe_code,
    reason = "Exported `coblang_rt_m20_json_parse` C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m20_json_parse(
    src_ptr: *const u8,
    src_len: i64,
    dst_ptr: *mut u8,
    plan_ptr: *const u8,
    plan_len: i64,
) -> i32 {
    // SAFETY: Caller guarantees valid slices.
    let src_bytes = unsafe { slice_in(src_ptr, src_len) };
    // SAFETY: Caller guarantees valid `plan_ptr`.
    let plan = unsafe { slice_in(plan_ptr, plan_len) };
    let mut r = PlanReader { buf: plan, pos: 0 };
    let (Some(flags), Some(dst_total_len)) = (r.u8(), r.u32()) else {
        return 1;
    };
    let Some(opts) = decode_json_parse_opts(&mut r, flags) else {
        return 1;
    };
    let Some(root_schema) = r.node() else {
        return 1;
    };
    // SAFETY: `dst_ptr` points to `dst_total_len` writable bytes.
    let dst_bytes = unsafe { slice_out(dst_ptr, i64::from(dst_total_len)) };
    let odo_map = with_m20_state(|st| std::mem::take(&mut st.staged_odo));

    let Some(mut target_tree) = build_parse_target_node(&root_schema, &odo_map, true) else {
        return 1;
    };
    let json_text = String::from_utf8_lossy(src_bytes);
    let (jc, js) = match json_parse(&json_text, &mut target_tree, &opts) {
        Ok(out) => {
            apply_parsed_target_to_record(&root_schema, &target_tree, dst_bytes, 0, true);
            (out.json_code.raw(), out.json_status.raw())
        }
        Err(_) => (100, JsonStatus::SYNTAX_ERROR.raw()),
    };
    with_m20_state(|st| {
        M20RuntimeState::set_i32_reg(&mut st.fixed.json_code, jc);
        M20RuntimeState::set_i32_reg(&mut st.fixed.json_status, js);
    });
    i32::from(jc != 0)
}

/// Decodes [`JsonParseOptions`] from `PlanReader`.
///
/// # Arguments
///
/// * `r` - Cursor over the binary `JSON PARSE` plan.
/// * `flags` - Bitmask of parse flags (`bit 0 = WITH DETAIL`).
pub(super) fn decode_json_parse_opts(
    r: &mut PlanReader<'_>,
    flags: u8,
) -> Option<JsonParseOptions> {
    let mut opts = JsonParseOptions::new().with_detail_mode(if (flags & 1) != 0 {
        JsonDetailMode::WithDetail
    } else {
        JsonDetailMode::Standard
    });
    let nm_cnt = r.u32()? as usize;
    for _ in 0..nm_cnt {
        let f_name = r.str16()?;
        let kind = r.u8()?;
        let ov_s = r.str16()?;
        if let Ok(cf) = CobolFieldName::try_new(&f_name) {
            let m = if kind == 0 {
                NameMapping::new(cf, NameOverride::Omitted)
            } else {
                NameMapping::new(cf, NameOverride::Rename(ov_s))
            };
            opts = opts.with_name_mapping(m);
        }
    }
    let sup_cnt = r.u32()? as usize;
    for _ in 0..sup_cnt {
        let f_name = r.str16()?;
        if let Ok(cf) = CobolFieldName::try_new(&f_name) {
            opts = opts.with_suppressed_field(cf);
        }
    }
    let bf_cnt = r.u32()? as usize;
    for _ in 0..bf_cnt {
        let f_name = r.str16()?;
        let t_lit = r.str16()?;
        let f_lit = r.str16()?;
        if let Ok(cf) = CobolFieldName::try_new(&f_name) {
            opts = opts.with_boolean_mapping(JsonBooleanMapping::new(cf, t_lit, f_lit));
        }
    }
    Some(opts)
}
