//! Audited clean-room C-ABI entrypoints for Milestone M20 (`XML GENERATE`/`PARSE`, `JSON GENERATE`/`PARSE`,
//! `XML-*`/`JSON-*` special registers, and Object-Oriented COBOL `CLASS-ID` / `INVOKE` dispatch).

/// Safe slice-based test wrappers for integration tests exercising `xml_json_oo_abi`.
#[doc(hidden)]
pub mod test_support {
    use core::ptr;

    use super::xml_json_abi::{slice_in, slice_out};
    use super::{
        M20RuntimeState, coblang_rt_m20_dec_push_numval, coblang_rt_m20_json_gen,
        coblang_rt_m20_json_parse, coblang_rt_m20_oo_invoke, coblang_rt_m20_oo_reg_class,
        coblang_rt_m20_oo_reg_method, coblang_rt_m20_set_count_dst, coblang_rt_m20_set_ns,
        coblang_rt_m20_xml_gen, coblang_rt_m20_xml_parse_begin, coblang_rt_m20_xml_parse_feed,
        coblang_rt_xml_parse_validated, with_m20_state,
    };

    /// Resets the singleton `M20RuntimeState` between integration tests.
    pub fn reset_m20_state() {
        with_m20_state(|st| *st = M20RuntimeState::default());
    }

    /// Exercises negative, zero, null, and valid slice guards on `slice_in` and `slice_out`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Tests null-pointer and negative-length guards of `slice_in` and `slice_out`."
    )]
    pub fn check_slice_guards() -> usize {
        let mut buf = [0_u8; 4];
        // SAFETY: Valid stack buffer and intentional null-pointer guard checks.
        unsafe {
            slice_in(buf.as_ptr(), -1).len()
                + slice_in(buf.as_ptr(), 0).len()
                + slice_in(ptr::null(), 4).len()
                + slice_in(buf.as_ptr(), 4).len()
                + slice_out(buf.as_mut_ptr(), -1).len()
                + slice_out(buf.as_mut_ptr(), 0).len()
                + slice_out(ptr::null_mut(), 4).len()
                + slice_out(buf.as_mut_ptr(), 4).len()
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_set_ns`].
    ///
    /// # Arguments
    ///
    /// * `ns` - Namespace URI slice.
    /// * `ns_len` - Effective length (`< 0` clears `NAMESPACE`).
    /// * `pfx` - Namespace prefix slice.
    /// * `pfx_len` - Effective length (`< 0` clears `NAMESPACE-PREFIX`).
    #[expect(
        unsafe_code,
        reason = "Forwards valid byte slices to `coblang_rt_m20_set_ns`."
    )]
    pub fn set_ns_checked(ns: &[u8], ns_len: i64, pfx: &[u8], pfx_len: i64) {
        // SAFETY: Caller slices cover non-negative lengths passed in tests.
        unsafe {
            coblang_rt_m20_set_ns(ns.as_ptr(), ns_len, pfx.as_ptr(), pfx_len);
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_set_count_dst`].
    ///
    /// # Arguments
    ///
    /// * `dst` - Destination field buffer.
    /// * `cnt_len` - Passed `cnt_len` (`<= 0` tests length guard).
    /// * `use_null` - When `true`, passes a null destination pointer.
    /// * `spec` - Serialized `RuntimeFieldSpec` bytes.
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices or null guard to `coblang_rt_m20_set_count_dst`."
    )]
    pub fn set_count_dst_checked(dst: &mut [u8], cnt_len: i64, use_null: bool, spec: &[u8]) {
        let p = if use_null {
            ptr::null_mut()
        } else {
            dst.as_mut_ptr()
        };
        let spec_len = i64::try_from(spec.len()).unwrap_or(0);
        // SAFETY: `p` is either null (handled by guard) or points to `dst`, and `spec` is valid.
        unsafe {
            coblang_rt_m20_set_count_dst(p, cnt_len, spec.as_ptr(), spec_len);
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_xml_gen`].
    ///
    /// # Arguments
    ///
    /// * `dst` - Destination XML buffer.
    /// * `src` - Source COBOL record bytes.
    /// * `plan` - Serialized `XML GENERATE` plan bytes.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices to `coblang_rt_m20_xml_gen`."
    )]
    pub fn xml_gen_slice(dst: &mut [u8], src: &[u8], plan: &[u8]) -> i32 {
        let dst_len = i64::try_from(dst.len()).unwrap_or(0);
        let plan_bytes_len = i64::try_from(plan.len()).unwrap_or(0);
        // SAFETY: `dst`, `src`, and `plan` are valid slices.
        unsafe {
            coblang_rt_m20_xml_gen(
                dst.as_mut_ptr(),
                dst_len,
                src.as_ptr(),
                plan.as_ptr(),
                plan_bytes_len,
            )
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_json_gen`].
    ///
    /// # Arguments
    ///
    /// * `dst` - Destination JSON buffer.
    /// * `src` - Source COBOL record bytes.
    /// * `plan` - Serialized `JSON GENERATE` plan bytes.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices to `coblang_rt_m20_json_gen`."
    )]
    pub fn json_gen_slice(dst: &mut [u8], src: &[u8], plan: &[u8]) -> i32 {
        let dst_len = i64::try_from(dst.len()).unwrap_or(0);
        let plan_bytes_len = i64::try_from(plan.len()).unwrap_or(0);
        // SAFETY: `dst`, `src`, and `plan` are valid slices.
        unsafe {
            coblang_rt_m20_json_gen(
                dst.as_mut_ptr(),
                dst_len,
                src.as_ptr(),
                plan.as_ptr(),
                plan_bytes_len,
            )
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_json_parse`].
    ///
    /// # Arguments
    ///
    /// * `src` - Input JSON text bytes.
    /// * `dst` - Destination COBOL record buffer.
    /// * `plan` - Serialized `JSON PARSE` plan bytes.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices to `coblang_rt_m20_json_parse`."
    )]
    pub fn json_parse_slice(src: &[u8], dst: &mut [u8], plan: &[u8]) -> i32 {
        let src_len = i64::try_from(src.len()).unwrap_or(0);
        let plan_bytes_len = i64::try_from(plan.len()).unwrap_or(0);
        // SAFETY: `src`, `dst`, and `plan` are valid slices.
        unsafe {
            coblang_rt_m20_json_parse(
                src.as_ptr(),
                src_len,
                dst.as_mut_ptr(),
                plan.as_ptr(),
                plan_bytes_len,
            )
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_xml_parse_begin`].
    ///
    /// # Arguments
    ///
    /// * `file` - Source file name bytes.
    /// * `line_no` - 1-based source line number.
    /// * `mode` - `0` = `Xmlss`, `1` = `Compat`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards valid filename slice to `coblang_rt_m20_xml_parse_begin`."
    )]
    pub fn xml_parse_begin_slice(file: &[u8], line_no: i32, mode: i32) -> i32 {
        let file_len = i64::try_from(file.len()).unwrap_or(0);
        // SAFETY: `file` is a valid slice.
        unsafe { coblang_rt_m20_xml_parse_begin(file.as_ptr(), file_len, line_no, mode) }
    }

    /// Safe wrapper around [`coblang_rt_xml_parse_validated`].
    ///
    /// # Arguments
    ///
    /// * `session_id` - Active `XML PARSE` session handle.
    /// * `ccsid` - Numeric CCSID (`0` when unset).
    /// * `schema_kind` - `0` = none, `1` = in-memory schema text, `2` = external file/`DDname`.
    /// * `schema` - Schema text or path bytes.
    #[expect(
        unsafe_code,
        reason = "Forwards valid schema slice to `coblang_rt_xml_parse_validated`."
    )]
    pub fn xml_parse_validated_slice(session_id: i32, ccsid: i32, schema_kind: i32, schema: &[u8]) {
        let schema_len = i64::try_from(schema.len()).unwrap_or(0);
        // SAFETY: `schema` is a valid slice.
        unsafe {
            coblang_rt_xml_parse_validated(
                session_id,
                ccsid,
                schema_kind,
                schema.as_ptr(),
                schema_len,
            );
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_xml_parse_feed`].
    ///
    /// # Arguments
    ///
    /// * `session_id` - Active `XML PARSE` session handle.
    /// * `chunk` - Input XML byte chunk.
    #[expect(
        unsafe_code,
        reason = "Forwards valid chunk slice to `coblang_rt_m20_xml_parse_feed`."
    )]
    pub fn xml_parse_feed_slice(session_id: i32, chunk: &[u8]) {
        let chunk_len = i64::try_from(chunk.len()).unwrap_or(0);
        // SAFETY: `chunk` is a valid slice.
        unsafe {
            coblang_rt_m20_xml_parse_feed(session_id, chunk.as_ptr(), chunk_len);
        }
    }

    /// Reads the active `XML-CODE` 4-byte signed integer register.
    #[must_use]
    pub fn read_xml_code() -> i32 {
        with_m20_state(|st| M20RuntimeState::get_i32_reg(*st.fixed.xml_code))
    }

    /// Writes `val` into the active `XML-CODE` 4-byte signed integer register.
    ///
    /// # Arguments
    ///
    /// * `val` - Signed 32-bit `XML-CODE` value to store.
    pub fn write_xml_code(val: i32) {
        with_m20_state(|st| M20RuntimeState::set_i32_reg(&mut st.fixed.xml_code, val));
    }

    /// Safe wrapper around [`coblang_rt_m20_oo_reg_class`].
    ///
    /// # Arguments
    ///
    /// * `cls` - External class name bytes.
    /// * `parents` - NUL-separated parent class names.
    /// * `init` - Initial instance storage template bytes.
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices to `coblang_rt_m20_oo_reg_class`."
    )]
    pub fn oo_reg_class_slice(cls: &[u8], parents: &[u8], init: &[u8]) {
        let cls_len = i64::try_from(cls.len()).unwrap_or(0);
        let parents_len = i64::try_from(parents.len()).unwrap_or(0);
        let init_len = i64::try_from(init.len()).unwrap_or(0);
        // SAFETY: `cls`, `parents`, and `init` are valid slices.
        unsafe {
            coblang_rt_m20_oo_reg_class(
                cls.as_ptr(),
                cls_len,
                parents.as_ptr(),
                parents_len,
                init.as_ptr(),
                init_len,
            );
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_oo_reg_method`].
    ///
    /// # Arguments
    ///
    /// * `cls` - External class name bytes.
    /// * `comp` - Compartment (`0=Factory, 1=Object`).
    /// * `meth` - Method name bytes.
    /// * `func` - Optional `extern "C" fn() -> i32` callback (`None` tests null guard).
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices and `extern \"C\"` pointer to `coblang_rt_m20_oo_reg_method`."
    )]
    pub fn oo_reg_method_checked(
        cls: &[u8],
        comp: i32,
        meth: &[u8],
        func: Option<extern "C" fn() -> i32>,
    ) {
        let cls_len = i64::try_from(cls.len()).unwrap_or(0);
        let meth_len = i64::try_from(meth.len()).unwrap_or(0);
        // SAFETY: `cls` and `meth` are valid slices and `func` is `None` or a valid `extern "C"` fn.
        unsafe {
            coblang_rt_m20_oo_reg_method(
                cls.as_ptr(),
                cls_len,
                comp,
                meth.as_ptr(),
                meth_len,
                func,
            );
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_oo_invoke`].
    ///
    /// # Arguments
    ///
    /// * `recv_kind` - Receiver kind (`0=Factory, 1=Object, 2=Super`).
    /// * `recv_handle` - Object handle when `recv_kind == 1`.
    /// * `cls` - Target class name bytes.
    /// * `meth` - Target method name bytes.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards valid slices to `coblang_rt_m20_oo_invoke`."
    )]
    pub fn oo_invoke_slice(recv_kind: i32, recv_handle: i64, cls: &[u8], meth: &[u8]) -> i32 {
        let cls_len = i64::try_from(cls.len()).unwrap_or(0);
        let meth_len = i64::try_from(meth.len()).unwrap_or(0);
        // SAFETY: `cls` and `meth` are valid slices and staged args/returns are stack-valid.
        unsafe {
            coblang_rt_m20_oo_invoke(
                recv_kind,
                recv_handle,
                cls.as_ptr(),
                cls_len,
                meth.as_ptr(),
                meth_len,
            )
        }
    }

    /// Safe wrapper around [`coblang_rt_m20_dec_push_numval`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Input numeric text bytes.
    /// * `mode` - `0` = `NUMVAL`, `1` = `NUMVAL-C`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Forwards valid byte slice to `coblang_rt_m20_dec_push_numval`."
    )]
    pub fn dec_push_numval_slice(raw: &[u8], mode: i32) -> i32 {
        let raw_len = i64::try_from(raw.len()).unwrap_or(0);
        // SAFETY: `raw` is a valid slice.
        unsafe { coblang_rt_m20_dec_push_numval(raw.as_ptr(), raw_len, mode) }
    }
}

/// Submodule `oo_runtime_abi` of `xml_json_oo_abi`.
mod oo_runtime_abi;
/// Submodule `xml_json_abi` of `xml_json_oo_abi`.
mod xml_json_abi;

use coblang_pic::MoveFieldDesc;
use coblang_xml_json::NameOverride;
use coblang_xml_json::cobol_runtime::{
    CobolGenericSuppress, CobolSuppressMask, CobolXmlStreamParser,
};
use std::collections::BTreeMap;

pub use self::oo_runtime_abi::{
    apply_single_parsed_target, coblang_rt_m20_dec_push_numval, coblang_rt_m20_oo_begin_invoke,
    coblang_rt_m20_oo_invoke, coblang_rt_m20_oo_push_arg, coblang_rt_m20_oo_reg_class,
    coblang_rt_m20_oo_reg_method, coblang_rt_m20_oo_self_data_ptr, coblang_rt_m20_oo_self_handle,
    coblang_rt_m20_xml_parse_after, coblang_rt_m20_xml_parse_begin, coblang_rt_m20_xml_parse_end,
    coblang_rt_m20_xml_parse_feed, coblang_rt_m20_xml_parse_next, coblang_rt_xml_parse_validated,
    encode_native_oo_handle,
};
use self::xml_json_abi::with_m20_state;
pub use self::xml_json_abi::{
    coblang_rt_m20_json_gen, coblang_rt_m20_json_parse, coblang_rt_m20_push_odo,
    coblang_rt_m20_reg_len, coblang_rt_m20_reg_ptr, coblang_rt_m20_set_count_dst,
    coblang_rt_m20_set_ns, coblang_rt_m20_xml_gen, write_staged_count,
};

/// Register ID for `XML-CODE` (`4`-byte native `i32`).
pub const M20_REG_XML_CODE: i32 = 0;

/// Register ID for `XML-INFORMATION` (`4`-byte native `i32`).
pub const M20_REG_XML_INFORMATION: i32 = 1;

/// Register ID for `XML-EVENT` (`30`-byte space-padded ASCII).
pub const M20_REG_XML_EVENT: i32 = 2;

/// Register ID for `XML-TEXT` (dynamic-length UTF-8/ASCII buffer).
pub const M20_REG_XML_TEXT: i32 = 3;

/// Register ID for `XML-NTEXT` (dynamic-length UTF-16LE buffer).
pub const M20_REG_XML_NTEXT: i32 = 4;

/// Register ID for `XML-NAMESPACE` (dynamic-length URI buffer).
pub const M20_REG_XML_NAMESPACE: i32 = 5;

/// Register ID for `XML-NNAMESPACE` (dynamic-length UTF-16LE URI buffer).
pub const M20_REG_XML_NNAMESPACE: i32 = 6;

/// Register ID for `XML-NAMESPACE-PREFIX` (dynamic-length prefix buffer).
pub const M20_REG_XML_NAMESPACE_PREFIX: i32 = 7;

/// Register ID for `XML-NNAMESPACE-PREFIX` (dynamic-length UTF-16LE prefix buffer).
pub const M20_REG_XML_NNAMESPACE_PREFIX: i32 = 8;

/// Register ID for `JSON-CODE` (`4`-byte native `i32`).
pub const M20_REG_JSON_CODE: i32 = 9;

/// Register ID for `JSON-STATUS` (`4`-byte native `i32`).
pub const M20_REG_JSON_STATUS: i32 = 10;

/// Register ID for `EXCEPTION-OBJECT` (`8`-byte OO object handle).
pub const M20_REG_EXCEPTION_OBJECT: i32 = 11;

/// Register ID for `MCS-STATUS` (`2`-byte ISO/IEC 1989:2023 MCS status code).
pub const M20_REG_MCS_STATUS: i32 = 12;

/// Non-null 1-byte sentinel returned when a dynamic `XML-*` register has length `0`.
static EMPTY_SENTINEL: u8 = b' ';

/// Heap-pinned fixed registers whose raw pointers remain stable across the entire run unit.
struct PinnedFixedRegisters {
    /// Stable 4-byte native `i32` backing `XML-CODE`.
    xml_code: Box<[u8; 4]>,
    /// Stable 4-byte native `i32` backing `XML-INFORMATION`.
    xml_info: Box<[u8; 4]>,
    /// Stable 30-byte ASCII buffer backing `XML-EVENT`.
    xml_event: Box<[u8; 30]>,
    /// Stable 4-byte native `i32` backing `JSON-CODE`.
    json_code: Box<[u8; 4]>,
    /// Stable 4-byte native `i32` backing `JSON-STATUS`.
    json_status: Box<[u8; 4]>,
    /// Stable 8-byte handle buffer backing `EXCEPTION-OBJECT`.
    exception_object: Box<[u8; 8]>,
    /// Stable 2-byte ASCII buffer backing `MCS-STATUS`.
    mcs_status: Box<[u8; 2]>,
}

/// Heap-pinned dynamic register buffer retaining older allocations so interior pointers stay valid.
#[derive(Default)]
struct DynamicRegBuffer {
    /// Active buffer slice (`ptr` + `len`).
    active: Box<[u8]>,
    /// Retired allocations retained for run-unit pointer stability.
    retired: Vec<Box<[u8]>>,
}

/// Staged `COUNT IN` destination descriptor and buffer pointer.
#[doc(hidden)]
#[derive(Debug)]
pub struct StagedCountTarget {
    /// Destination field pointer.
    pub ptr: usize,
    /// Destination field byte length.
    pub len: usize,
    /// Decoded `MoveFieldDesc`.
    pub desc: MoveFieldDesc,
}

/// Compiled OO method entrypoint signature (`extern "C" fn() -> i32`).
type OoMethodEntryFn = extern "C" fn() -> i32;

/// Registered OO class runtime entry.
struct RegisteredOoClass {
    /// Ordered immediate superclass external names.
    parents: Vec<String>,
    /// Initial instance byte template for `"new"`.
    init_template: Vec<u8>,
    /// Method function pointers keyed by `(comp: i32, UPPERCASE_METHOD_NAME)`.
    methods: BTreeMap<(i32, String), OoMethodEntryFn>,
}

/// Allocated OO instance or factory singleton entry.
struct OoHeapInstance {
    /// Owning external class name.
    class_ext: String,
    /// Compartment (`0` = Factory singleton, `1` = Object instance).
    comp: i32,
    /// Pinned instance `WORKING-STORAGE` buffer.
    storage: Box<[u8]>,
}

/// Active streaming `XML PARSE` session bundling parser state and optional `WITH ENCODING` CCSID.
struct XmlParseSessionEntry {
    /// Underlying streaming XML parser & schema validator.
    parser: CobolXmlStreamParser,
    /// Optional `WITH ENCODING <ccsid>` numeric CCSID applied to incoming byte segments.
    encoding_ccsid: Option<u32>,
}

/// Complete run-unit M20 state guarded by a process-wide mutex.
#[derive(Default)]
struct M20RuntimeState {
    /// Fixed-width special registers.
    fixed: PinnedFixedRegisters,
    /// Dynamic `XML-TEXT`.
    xml_text: DynamicRegBuffer,
    /// Dynamic `XML-NTEXT` (UTF-16LE).
    xml_ntext: DynamicRegBuffer,
    /// Dynamic `XML-NAMESPACE`.
    xml_ns: DynamicRegBuffer,
    /// Dynamic `XML-NNAMESPACE` (UTF-16LE).
    xml_nns: DynamicRegBuffer,
    /// Dynamic `XML-NAMESPACE-PREFIX`.
    xml_pfx: DynamicRegBuffer,
    /// Dynamic `XML-NNAMESPACE-PREFIX` (UTF-16LE).
    xml_npfx: DynamicRegBuffer,
    /// Staged `NAMESPACE` bytes for next `XML GENERATE`.
    staged_ns: Option<Vec<u8>>,
    /// Staged `NAMESPACE-PREFIX` bytes for next `XML GENERATE`.
    staged_pfx: Option<Vec<u8>>,
    /// Staged `COUNT IN` target for next `XML`/`JSON GENERATE`.
    staged_count: Option<StagedCountTarget>,
    /// Staged dynamic ODO counts keyed by `DataItemId`.
    staged_odo: BTreeMap<u32, usize>,
    /// Active streaming `XML PARSE` sessions keyed by `session_id`.
    xml_sessions: BTreeMap<i32, XmlParseSessionEntry>,
    /// Next `XML PARSE` session ID (`>= 1`).
    next_session_id: i32,
    /// Registered OO classes keyed by uppercase external class name.
    oo_classes: BTreeMap<String, RegisteredOoClass>,
    /// Allocated OO instances & factory singletons keyed by `handle >= 1`.
    oo_instances: BTreeMap<i64, OoHeapInstance>,
    /// Factory singleton handle cache keyed by uppercase external class name.
    oo_factory_handles: BTreeMap<String, i64>,
    /// Next OO handle (`>= 1`).
    next_oo_handle: i64,
    /// Active `(self_handle, self_data_ptr)` call stack across nested `INVOKE`s.
    oo_self_stack: Vec<(i64, usize)>,
    /// Staged `(arg_ptr, arg_len)` arguments for next `INVOKE`.
    oo_staged_args: Vec<(usize, usize)>,
    /// Staged `(ret_ptr, ret_len)` return buffer for next `INVOKE`.
    oo_staged_ret: Option<(usize, usize)>,
}

/// Updates the 2-byte `MCS-STATUS` special register (`M20_REG_MCS_STATUS`).
///
/// # Arguments
///
/// * `status` - Two-byte ASCII status code (e.g. `*b"00"`, `*b"10"`, `*b"21"`, `*b"24"`).
pub(crate) fn set_mcs_status_bytes(status: [u8; 2]) {
    with_m20_state(|st| {
        *st.fixed.mcs_status = status;
    });
}

/// Decoded binary tree schema node for `XML`/`JSON` record traversal.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct SchemaNode {
    /// `DataItemId`.
    pub field_id: u32,
    /// Original COBOL field name.
    pub raw_name: String,
    /// Byte offset from enclosing group/record start.
    pub rel_offset: usize,
    /// Single-occurrence byte length.
    pub elem_len: usize,
    /// Maximum static `OCCURS` count (`0` when scalar).
    pub max_occurs: usize,
    /// Optional ODO `DataItemId` (`None` when static).
    pub odo_id: Option<u32>,
    /// Payload (`Elementary` vs `Group`).
    pub payload: SchemaPayload,
}

/// Leaf vs group payload of [`SchemaNode`].
#[doc(hidden)]
#[derive(Debug, Clone)]
pub enum SchemaPayload {
    /// Elementary field with category tag and runtime `MoveFieldDesc`.
    Elementary {
        /// `0` = `Alpha`, `1` = `AlphaRight`, `2` = `Numeric`, `3` = `NumericEdited`.
        cat_tag: u8,
        /// Decoded `MoveFieldDesc`.
        desc: MoveFieldDesc,
    },
    /// Group with ordered child nodes.
    Group(Vec<SchemaNode>),
}

/// Binary cursor for decoding M20 schema plans.
struct PlanReader<'a> {
    /// Plan bytes.
    buf: &'a [u8],
    /// Read offset.
    pos: usize,
}

/// Decoded `(name_overrides, field_suppress, generic_suppress)` tuple.
type CommonGenRules = (
    BTreeMap<u32, NameOverride>,
    BTreeMap<u32, CobolSuppressMask>,
    Vec<CobolGenericSuppress>,
);
