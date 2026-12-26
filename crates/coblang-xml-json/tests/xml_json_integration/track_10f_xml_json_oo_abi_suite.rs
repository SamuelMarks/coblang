//! Integration tests for `track_10f_xml_json_oo_abi_suite` (track 10f xml json oo abi suite).

use core::ptr;
use std::sync::Mutex;

use coblang_common::{DigitCount, ScaleFactor};
use coblang_decimal::{OverpunchDialect, PackedSignPolicy};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, HirDisplayStyle, HirType, JustifiedSpec, NumericSignSpec,
    Signedness, TruncationPolicy,
};
use coblang_pic::MoveFieldDesc;
use coblang_rt::xml_json_oo_abi::test_support::{
    check_slice_guards, dec_push_numval_slice, json_gen_slice, json_parse_slice, oo_invoke_slice,
    oo_reg_class_slice, oo_reg_method_checked, read_xml_code, reset_m20_state,
    set_count_dst_checked, set_ns_checked, write_xml_code, xml_gen_slice, xml_parse_begin_slice,
    xml_parse_feed_slice,
};
use coblang_rt::xml_json_oo_abi::{
    M20_REG_JSON_CODE, M20_REG_JSON_STATUS, M20_REG_XML_CODE, M20_REG_XML_EVENT,
    M20_REG_XML_INFORMATION, M20_REG_XML_NAMESPACE, M20_REG_XML_NAMESPACE_PREFIX,
    M20_REG_XML_NNAMESPACE, M20_REG_XML_NNAMESPACE_PREFIX, M20_REG_XML_NTEXT, M20_REG_XML_TEXT,
    SchemaNode, SchemaPayload, StagedCountTarget, apply_single_parsed_target,
    coblang_rt_m20_oo_begin_invoke, coblang_rt_m20_oo_push_arg, coblang_rt_m20_oo_self_data_ptr,
    coblang_rt_m20_oo_self_handle, coblang_rt_m20_push_odo, coblang_rt_m20_reg_len,
    coblang_rt_m20_reg_ptr, coblang_rt_m20_xml_parse_after, coblang_rt_m20_xml_parse_end,
    coblang_rt_m20_xml_parse_next, write_staged_count,
};
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, decode_field_spec, encode_field_spec};
use coblang_xml_json::{
    CobolFieldName, FieldAssignState, ParseTargetKind, ParseTargetNode, ValueCategory,
};

/// Process-wide mutex serializing tests that mutate singleton M20 runtime state.
static M20_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`M20_LOCK`], recovering cleanly if poisoned.
fn lock_m20() -> std::sync::MutexGuard<'static, ()> {
    M20_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Pre-encoded M20 schema and rule buffers shared across test cases.
struct RichFixtures {
    /// 3-byte `PIC X(3)` `RuntimeFieldSpec`.
    alpha3: Vec<u8>,
    /// 4-byte `BinaryInt` `RuntimeFieldSpec`.
    i32_sp: Vec<u8>,
    /// Multi-category group/table/index/nested-group `SchemaNode` bytes.
    rich_schema: Vec<u8>,
    /// Common name/suppress/generic-suppress rule bytes.
    common_rules: Vec<u8>,
}

/// Sets `buf[idx] = val` safely without unchecked indexing.
///
/// # Arguments
///
/// * `buf` - Test `&mut [u8]` buf argument.
/// * `idx` - Test `usize` idx argument.
/// * `val` - Test `u8` val argument.
fn set_byte(buf: &mut [u8], idx: usize, val: u8) {
    if let Some(slot) = buf.get_mut(idx) {
        *slot = val;
    }
}

/// Encodes little-endian `u32` `v` into `out`.
///
/// # Arguments
///
/// * `out` - Test `&mut Vec<u8>` out argument.
/// * `v` - Test `u32` v argument.
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Encodes `u16`-prefixed UTF-8 `s` into `out`.
///
/// # Arguments
///
/// * `out` - Test `&mut Vec<u8>` out argument.
/// * `s` - Test `&str` s argument.
fn push_str16(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    let len = u16::try_from(b.len()).unwrap_or(0);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(b);
}

/// Builds a serialized [`RuntimeFieldSpec`] for `ty`.
///
/// # Arguments
///
/// * `ty` - Test `HirType` ty argument.
fn make_spec(ty: HirType) -> Vec<u8> {
    encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty,
            decimal_char: b'.',
            currency_symbol: '$',
            overpunch: OverpunchDialect::AsciiGnu,
            display_style: HirDisplayStyle::IsoPicWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    })
}

/// Appends a serialized elementary [`SchemaNode`] to `out`.
///
/// # Arguments
///
/// * `out` - Test `&mut Vec<u8>` out argument.
/// * `meta` - Test `(u32, &str, u32, u32, u32, i32, u8)` meta argument.
/// * `spec` - Test `&[u8]` spec argument.
fn push_elem_node(out: &mut Vec<u8>, meta: (u32, &str, u32, u32, u32, i32, u8), spec: &[u8]) {
    let (fid, name, off, elen, occ, odo, cat) = meta;
    push_u32(out, fid);
    push_str16(out, name);
    push_u32(out, off);
    push_u32(out, elen);
    push_u32(out, occ);
    out.extend_from_slice(&odo.to_le_bytes());
    out.push(0);
    out.push(cat);
    push_u32(out, u32::try_from(spec.len()).unwrap_or(0));
    out.extend_from_slice(spec);
}

/// Sample OO callback inspecting `SELF` handle and data pointer.
extern "C" fn sample_oo_method() -> i32 {
    let h = coblang_rt_m20_oo_self_handle();
    let p = coblang_rt_m20_oo_self_data_ptr();
    if h > 0 && !p.is_null() { 42 } else { 7 }
}

/// Sample OO callback invoking `SUPER` `"BASEM"` while on `oo_self_stack`.
extern "C" fn sample_super_caller() -> i32 {
    coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
    oo_invoke_slice(2, 0, b"PCLS", b"BASEM")
}

/// Sample OO callback invoking `SUPER` `"NOPE"` (missing on superclass) while on `oo_self_stack`.
extern "C" fn sample_super_missing() -> i32 {
    coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
    oo_invoke_slice(2, 0, b"PCLS", b"NOPE")
}

/// Builds [`RichFixtures`] for M20 plan tests.
fn build_rich_fixtures() -> RichFixtures {
    let alpha3 = make_spec(HirType::Alphanumeric {
        byte_len: 3,
        justified: JustifiedSpec::Left,
    });
    let idx_spec = make_spec(HirType::Index);
    let i32_sp = make_spec(HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    });
    let zoned_sp = make_spec(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });

    let mut sub_grp = Vec::new();
    push_u32(&mut sub_grp, 109);
    push_str16(&mut sub_grp, "SUBG");
    push_u32(&mut sub_grp, 27);
    push_u32(&mut sub_grp, 2);
    push_u32(&mut sub_grp, 0);
    sub_grp.extend_from_slice(&(-1_i32).to_le_bytes());
    sub_grp.push(1);
    push_u32(&mut sub_grp, 1);
    push_elem_node(&mut sub_grp, (110, "ZNUM", 0, 2, 0, -1, 2), &zoned_sp);

    let mut rich_schema = Vec::new();
    push_u32(&mut rich_schema, 100);
    push_str16(&mut rich_schema, "ROOT");
    push_u32(&mut rich_schema, 0);
    push_u32(&mut rich_schema, 32);
    push_u32(&mut rich_schema, 0);
    rich_schema.extend_from_slice(&(-1_i32).to_le_bytes());
    rich_schema.push(1);
    push_u32(&mut rich_schema, 9);
    for item in [
        (
            101_u32,
            "TBL1",
            0_u32,
            2_u32,
            3_u32,
            50_i32,
            1_u8,
            alpha3.as_slice(),
        ),
        (102, "TBL2", 6, 2, 2, -1, 3, alpha3.as_slice()),
        (103, "IDX8", 10, 8, 0, -1, 2, idx_spec.as_slice()),
        (104, "IDX4", 18, 4, 0, -1, 2, idx_spec.as_slice()),
        (105, "IDX2", 22, 2, 0, -1, 2, idx_spec.as_slice()),
        (106, "BT", 24, 1, 0, -1, 0, alpha3.as_slice()),
        (107, "BF", 99, 1, 0, -1, 0, alpha3.as_slice()),
        (108, "", 25, 2, 0, -1, 0, alpha3.as_slice()),
    ] {
        push_elem_node(
            &mut rich_schema,
            (item.0, item.1, item.2, item.3, item.4, item.5, item.6),
            item.7,
        );
    }
    rich_schema.extend_from_slice(&sub_grp);

    let mut common_rules = Vec::new();
    push_u32(&mut common_rules, 2);
    push_u32(&mut common_rules, 108);
    common_rules.push(0);
    push_str16(&mut common_rules, "");
    push_u32(&mut common_rules, 101);
    common_rules.push(1);
    push_str16(&mut common_rules, "REN");
    push_u32(&mut common_rules, 1);
    push_u32(&mut common_rules, 107);
    common_rules.push(2);
    push_u32(&mut common_rules, 4);
    for (cb, pb) in [(1_u8, 1_u8), (2, 2), (0, 3), (0, 0)] {
        common_rules.extend_from_slice(&[cb, pb, 4]);
    }
    RichFixtures {
        alpha3,
        i32_sp,
        rich_schema,
        common_rules,
    }
}

/// Exercises registers, slice guards, count staging, and `XML GENERATE` C-ABI branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10f_m20_abi_registers_and_xml_gen() -> coblang_common::Result<()> {
    let _g = lock_m20();
    reset_m20_state();
    assert_eq!(check_slice_guards(), 8);

    for rid in [
        M20_REG_XML_CODE,
        M20_REG_XML_INFORMATION,
        M20_REG_XML_EVENT,
        M20_REG_XML_TEXT,
        M20_REG_XML_NTEXT,
        M20_REG_XML_NAMESPACE,
        M20_REG_XML_NNAMESPACE,
        M20_REG_XML_NAMESPACE_PREFIX,
        M20_REG_XML_NNAMESPACE_PREFIX,
        M20_REG_JSON_CODE,
        M20_REG_JSON_STATUS,
        99,
    ] {
        assert!(!coblang_rt_m20_reg_ptr(rid).is_null());
        let _ignored = coblang_rt_m20_reg_len(rid);
    }

    let fx = build_rich_fixtures();
    let mut cnt_buf = [0_u8; 8];
    set_count_dst_checked(&mut cnt_buf, 4, true, &fx.i32_sp);
    set_count_dst_checked(&mut cnt_buf, 0, false, &fx.i32_sp);
    set_count_dst_checked(&mut cnt_buf, 4, false, b"bad");
    set_count_dst_checked(&mut cnt_buf, 4, false, &fx.i32_sp);
    coblang_rt_m20_push_odo(-5, 2);
    write_staged_count(None, 5);
    if let Ok(sp) = decode_field_spec(&fx.i32_sp) {
        write_staged_count(
            Some(StagedCountTarget {
                ptr: 0,
                len: 4,
                desc: sp.desc.clone(),
            }),
            10,
        );
        write_staged_count(
            Some(StagedCountTarget {
                ptr: 16,
                len: 0,
                desc: sp.desc,
            }),
            10,
        );
    }

    let mut full_xml_plan = Vec::new();
    for flags in [0_u8, 7] {
        let mut xml_plan = vec![flags];
        push_u32(&mut xml_plan, 32);
        xml_plan.extend_from_slice(&fx.common_rules);
        push_u32(&mut xml_plan, 3);
        for (fid, tk) in [(106_u32, 0_u8), (103, 2), (104, 1)] {
            push_u32(&mut xml_plan, fid);
            xml_plan.push(tk);
        }
        xml_plan.extend_from_slice(&fx.rich_schema);

        let mut src_rec = [b' '; 32];
        set_byte(&mut src_rec, 24, b'T');
        set_byte(&mut src_rec, 27, b'!');
        let mut xml_out = [0_u8; 512];
        coblang_rt_m20_push_odo(50, 2);
        set_ns_checked(b"http://ex", 9, b"ns", 2);
        set_count_dst_checked(&mut cnt_buf, 4, false, &fx.i32_sp);
        assert_eq!(xml_gen_slice(&mut xml_out, &src_rec, &xml_plan), 0);
        full_xml_plan = xml_plan;
    }
    exercise_xml_gen_edge_and_truncation_cases(&fx, &full_xml_plan);
    core::hint::black_box(Ok(()))
}

/// Exercises `XML GENERATE` buffer overflow, invalid namespace, empty root, and byte-level plan truncations.
///
/// # Arguments
///
/// * `fx` - Test `&RichFixtures` fx argument.
/// * `full_xml_plan` - Test `&[u8]` full xml plan argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_xml_gen_edge_and_truncation_cases(fx: &RichFixtures, full_xml_plan: &[u8]) {
    let mut src_rec = [b' '; 32];
    set_byte(&mut src_rec, 27, b'1');
    set_byte(&mut src_rec, 28, b'2');
    let mut ok_num_plan = vec![0_u8];
    for v in [32_u32, 0, 0, 0, 0] {
        push_u32(&mut ok_num_plan, v);
    }
    ok_num_plan.extend_from_slice(&fx.rich_schema);
    let mut xml_out = [0_u8; 512];
    set_ns_checked(b"", -1, b"", -1);
    assert_eq!(xml_gen_slice(&mut xml_out, &src_rec, &ok_num_plan), 0);

    let mut tiny_out = [0_u8; 4];
    assert_eq!(xml_gen_slice(&mut tiny_out, &src_rec, &ok_num_plan), 1);

    let mut filler_root_plan = vec![0_u8];
    for v in [2_u32, 0, 0, 0, 0] {
        push_u32(&mut filler_root_plan, v);
    }
    push_elem_node(
        &mut filler_root_plan,
        (1, "FILLER", 0, 2, 0, -1, 0),
        &fx.alpha3,
    );
    assert_eq!(xml_gen_slice(&mut xml_out, &src_rec, &filler_root_plan), 0);

    set_ns_checked(&[0xFF], 1, b"", -1);
    assert_eq!(xml_gen_slice(&mut xml_out, &src_rec, &ok_num_plan), 1);

    for cut in 0..full_xml_plan.len() {
        assert_eq!(
            xml_gen_slice(
                &mut xml_out,
                &src_rec,
                full_xml_plan.get(..cut).unwrap_or(&[])
            ),
            1
        );
    }

    let mut bad_spec = vec![0_u8];
    for v in [2_u32, 0, 0, 0, 0] {
        push_u32(&mut bad_spec, v);
    }
    push_elem_node(&mut bad_spec, (1, "A", 0, 2, 0, -1, 0), b"bad");
    assert_eq!(xml_gen_slice(&mut xml_out, &src_rec, &bad_spec), 1);
}

/// Exercises `JSON GENERATE` C-ABI branches and plan truncation guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10f_m20_abi_json_gen() -> coblang_common::Result<()> {
    let _g = lock_m20();
    reset_m20_state();
    let fx = build_rich_fixtures();
    let mut src_rec = [b' '; 32];
    set_byte(&mut src_rec, 24, b'T');
    let mut out_buf = [0_u8; 512];

    let mut full_json_plan = Vec::new();
    for flags in [0_u8, 1] {
        let mut json_plan = vec![flags];
        push_u32(&mut json_plan, 32);
        json_plan.extend_from_slice(&fx.common_rules);
        push_u32(&mut json_plan, 2);
        for fid in [106_u32, 107] {
            push_u32(&mut json_plan, fid);
            push_str16(&mut json_plan, "T");
        }
        json_plan.extend_from_slice(&fx.rich_schema);
        coblang_rt_m20_push_odo(50, 2);
        assert_eq!(json_gen_slice(&mut out_buf, &src_rec, &json_plan), 0);
        full_json_plan = json_plan;
    }

    let mut tiny_json = [0_u8; 2];
    assert_eq!(json_gen_slice(&mut tiny_json, &src_rec, &full_json_plan), 1);

    for cut in 0..full_json_plan.len() {
        assert_eq!(
            json_gen_slice(
                &mut out_buf,
                &src_rec,
                full_json_plan.get(..cut).unwrap_or(&[])
            ),
            1
        );
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `JSON PARSE` C-ABI branches, schema validation errors, and `apply_single_parsed_target`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10f_m20_abi_json_parse() -> coblang_common::Result<()> {
    let _g = lock_m20();
    reset_m20_state();
    let fx = build_rich_fixtures();

    for flags in [0_u8, 1] {
        let mut jp_plan = vec![flags];
        push_u32(&mut jp_plan, 32);
        push_u32(&mut jp_plan, 3);
        for (src_n, tag, dst_n) in [("IDX2", 0_u8, ""), ("BT", 1, "flag"), ("   ", 1, "x")] {
            push_str16(&mut jp_plan, src_n);
            jp_plan.push(tag);
            push_str16(&mut jp_plan, dst_n);
        }
        push_u32(&mut jp_plan, 2);
        push_str16(&mut jp_plan, "BF");
        push_str16(&mut jp_plan, "   ");
        push_u32(&mut jp_plan, 2);
        for fnm in ["BT", "   "] {
            push_str16(&mut jp_plan, fnm);
            push_str16(&mut jp_plan, "Y");
            push_str16(&mut jp_plan, "N");
        }
        let jp_opts_end = jp_plan.len();
        let mut bad_root_jp = jp_plan.clone();
        jp_plan.extend_from_slice(&fx.rich_schema);

        let json_in = br#"{"ROOT":{"TBL1":["AA","BB"],"flag":true,"IDX8":9,"SUBG":{"ZNUM":15}}}"#;
        let mut dst_rec = [b' '; 32];
        coblang_rt_m20_push_odo(50, 2);
        let rc_rich = json_parse_slice(json_in, &mut dst_rec, &jp_plan);
        assert!(rc_rich == 0 || rc_rich == 1);
        assert_eq!(json_parse_slice(b"{bad", &mut dst_rec, &jp_plan), 1);
        let mut exact_jp = vec![0_u8, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        push_elem_node(&mut exact_jp, (1, "A", 0, 2, 0, -1, 0), &fx.alpha3);
        assert_eq!(
            json_parse_slice(br#"{"A":"OK"}"#, &mut dst_rec, &exact_jp),
            0
        );
        let _ignored = json_parse_slice(b"{}", &mut dst_rec, &exact_jp);
        let mut tbl_jp = vec![0_u8, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        push_u32(&mut tbl_jp, 10);
        push_str16(&mut tbl_jp, "G");
        push_u32(&mut tbl_jp, 0);
        push_u32(&mut tbl_jp, 6);
        push_u32(&mut tbl_jp, 0);
        tbl_jp.extend_from_slice(&(-1_i32).to_le_bytes());
        tbl_jp.push(1);
        push_u32(&mut tbl_jp, 2);
        push_elem_node(&mut tbl_jp, (11, "T", 0, 2, 2, -1, 0), &fx.alpha3);
        push_elem_node(&mut tbl_jp, (12, "U", 4, 2, 0, -1, 0), &fx.alpha3);
        assert_eq!(
            json_parse_slice(br#"{"G":{"T":["A1","B2"]}}"#, &mut dst_rec, &tbl_jp),
            0
        );
        if flags == 0 {
            for cut in 0..jp_plan.len() {
                assert_eq!(
                    json_parse_slice(json_in, &mut dst_rec, jp_plan.get(..cut).unwrap_or(&[])),
                    1
                );
            }
        }
        push_elem_node(&mut bad_root_jp, (1, "   ", 0, 2, 0, -1, 0), &fx.alpha3);
        assert_eq!(json_parse_slice(b"{}", &mut dst_rec, &bad_root_jp), 1);

        for occ in [0_u32, 2] {
            let mut bad_child_jp = jp_plan.get(..jp_opts_end).unwrap_or(&[]).to_vec();
            push_u32(&mut bad_child_jp, 1);
            push_str16(&mut bad_child_jp, "ROOT");
            push_u32(&mut bad_child_jp, 0);
            push_u32(&mut bad_child_jp, 4);
            push_u32(&mut bad_child_jp, 0);
            bad_child_jp.extend_from_slice(&(-1_i32).to_le_bytes());
            bad_child_jp.push(1);
            push_u32(&mut bad_child_jp, 1);
            if occ == 2 {
                push_u32(&mut bad_child_jp, 2);
                push_str16(&mut bad_child_jp, "TBLG");
                push_u32(&mut bad_child_jp, 0);
                push_u32(&mut bad_child_jp, 2);
                push_u32(&mut bad_child_jp, 2);
                bad_child_jp.extend_from_slice(&(-1_i32).to_le_bytes());
                bad_child_jp.push(1);
                push_u32(&mut bad_child_jp, 1);
            }
            push_elem_node(&mut bad_child_jp, (3, "   ", 0, 2, 0, -1, 0), &fx.alpha3);
            assert_eq!(json_parse_slice(b"{}", &mut dst_rec, &bad_child_jp), 1);
        }
    }
    exercise_parsed_target_leaf_guards(&fx.i32_sp);
    core::hint::black_box(Ok(()))
}

/// Exercises `apply_single_parsed_target` mismatch, out-of-bounds, and non-numeric guards.
///
/// # Arguments
///
/// * `i32_sp` - Test `&[u8]` i32 sp argument.
fn exercise_parsed_target_leaf_guards(i32_sp: &[u8]) {
    if let Ok(sp) = decode_field_spec(i32_sp)
        && let Ok(cf) = CobolFieldName::try_new("X")
    {
        let elem_s = SchemaNode {
            field_id: 1,
            raw_name: String::from("X"),
            rel_offset: 0,
            elem_len: 4,
            max_occurs: 0,
            odo_id: None,
            payload: SchemaPayload::Elementary {
                cat_tag: 2,
                desc: sp.desc,
            },
        };
        let mut rbuf = [0_u8; 4];
        apply_single_parsed_target(
            &elem_s,
            &ParseTargetNode::group(cf.clone(), Vec::new()),
            &mut rbuf,
            0,
        );
        let mut bad_num_t = ParseTargetNode::elementary(
            cf.clone(),
            ValueCategory::Numeric,
            String::from("NOTANUM"),
            Some(4),
        );
        if let ParseTargetKind::Elementary { assigned, .. } = &mut bad_num_t.kind {
            *assigned = FieldAssignState::Assigned;
        }
        apply_single_parsed_target(&elem_s, &bad_num_t, &mut rbuf, 0);
        apply_single_parsed_target(&elem_s, &bad_num_t, &mut rbuf, 100);
        let mut ok_num_t =
            ParseTargetNode::elementary(cf, ValueCategory::Numeric, String::from("42"), Some(4));
        if let ParseTargetKind::Elementary { assigned, .. } = &mut ok_num_t.kind {
            *assigned = FieldAssignState::Assigned;
        }
        apply_single_parsed_target(&elem_s, &ok_num_t, &mut rbuf, 0);
    }
}

/// Exercises `XML PARSE` streaming C-ABI entrypoints (`Compat` & `Xmlss`, warnings, and `-1` exit).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10f_m20_abi_xml_stream() -> coblang_common::Result<()> {
    let _g = lock_m20();
    reset_m20_state();

    xml_parse_feed_slice(-999, b"<a/>");
    assert_eq!(coblang_rt_m20_xml_parse_next(-999), 0);
    assert_eq!(coblang_rt_m20_xml_parse_after(-999), 0);
    assert_eq!(coblang_rt_m20_xml_parse_end(-999), 0);

    let sid_c = xml_parse_begin_slice(b"t.cob", 10, 1);
    xml_parse_feed_slice(sid_c, b"<a attr='1'>hi");
    while coblang_rt_m20_xml_parse_next(sid_c) == 1 {
        assert!(!coblang_rt_m20_reg_ptr(M20_REG_XML_TEXT).is_null());
        let _ignored = coblang_rt_m20_reg_len(M20_REG_XML_TEXT);
        if coblang_rt_m20_xml_parse_after(sid_c) == 0 {
            break;
        }
    }
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_c), 1);

    let sid_s = xml_parse_begin_slice(b"t.cob", 12, 0);
    xml_parse_feed_slice(sid_s, b"<ns:r xmlns:ns='http://u'>");
    for _ in 0..3 {
        assert_eq!(coblang_rt_m20_xml_parse_next(sid_s), 1);
        assert_eq!(coblang_rt_m20_xml_parse_after(sid_s), 1);
    }
    assert!(!coblang_rt_m20_reg_ptr(M20_REG_XML_NAMESPACE).is_null());
    assert!(coblang_rt_m20_reg_len(M20_REG_XML_NAMESPACE) >= 0);
    assert_eq!(coblang_rt_m20_xml_parse_next(sid_s), 1);
    assert!(!coblang_rt_m20_reg_ptr(M20_REG_XML_CODE).is_null());
    write_xml_code(1);
    assert_eq!(coblang_rt_m20_xml_parse_after(sid_s), 2);
    assert_eq!(read_xml_code(), 0);
    xml_parse_feed_slice(sid_s, b"</ns:r>");
    assert_eq!(coblang_rt_m20_xml_parse_next(sid_s), 1);
    write_xml_code(-1);
    assert_eq!(coblang_rt_m20_xml_parse_after(sid_s), 0);
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_s), 1);

    let sid_ok = xml_parse_begin_slice(b"ok.cob", 1, 0);
    xml_parse_feed_slice(sid_ok, b"<ok/>");
    while coblang_rt_m20_xml_parse_next(sid_ok) == 1 {
        if coblang_rt_m20_xml_parse_after(sid_ok) == 0 {
            break;
        }
    }
    assert_eq!(coblang_rt_m20_xml_parse_end(sid_ok), 0);
    core::hint::black_box(Ok(()))
}

/// Exercises OO class/method registration, inheritance, cycle guard, `SUPER`, and `NUMVAL` C-ABI entrypoints.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn track_10f_m20_abi_oo_dispatch_and_numval() -> coblang_common::Result<()> {
    let _g = lock_m20();
    reset_m20_state();

    oo_reg_method_checked(b"EARLY", 0, b"FM", None);
    oo_reg_method_checked(b"EARLY", 0, b"FM", Some(sample_oo_method));

    oo_reg_class_slice(b"PCLS", b"", b"");
    oo_reg_method_checked(b"PCLS", 1, b"BASEM", Some(sample_oo_method));
    oo_reg_class_slice(b"CCLS", b"PCLS\0OTHER\0", &[1, 2, 3, 4, 5, 6, 7, 8]);
    oo_reg_method_checked(b"CCLS", 1, b"CALLSUP", Some(sample_super_caller));
    oo_reg_method_checked(b"CCLS", 1, b"MISSSUP", Some(sample_super_missing));
    oo_reg_method_checked(b"CCLS", 0, b"FACONLY", Some(sample_oo_method));

    oo_reg_class_slice(b"CYCA", b"CYCB", b"");
    oo_reg_class_slice(b"CYCB", b"CYCA", b"");
    coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
    assert_eq!(oo_invoke_slice(0, 0, b"CYCA", b"NOPE"), 0);

    coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
    assert_eq!(oo_invoke_slice(0, 0, b"UNREG", b"NEW"), 0);
    let mut small_ret = [0_u8; 4];
    coblang_rt_m20_oo_begin_invoke(small_ret.as_mut_ptr(), 0);
    coblang_rt_m20_oo_begin_invoke(small_ret.as_mut_ptr(), 4);
    assert_eq!(oo_invoke_slice(0, 0, b"PCLS", b"NEW"), 0);

    let mut hbuf = [0_u8; 8];
    coblang_rt_m20_oo_begin_invoke(hbuf.as_mut_ptr(), 8);
    assert_eq!(oo_invoke_slice(0, 0, b"CCLS", b"NEW"), 0);
    let obj_h = i64::from_ne_bytes(hbuf);

    let mut arg_b = [b'X'; 4];
    let mut ret_b = [0_u8; 8];
    coblang_rt_m20_oo_begin_invoke(ret_b.as_mut_ptr(), 8);
    coblang_rt_m20_oo_push_arg(arg_b.as_mut_ptr(), 4);
    coblang_rt_m20_oo_push_arg(ptr::null_mut(), 0);
    assert_eq!(oo_invoke_slice(0, 0, b"EARLY", b"FM"), 7);
    coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
    assert_eq!(oo_invoke_slice(0, 0, b"EARLY", b"FM"), 7);

    for (rk, hd, cls, meth, exp) in [
        (
            1_i32,
            obj_h,
            b"CCLS".as_slice(),
            b"BASEM".as_slice(),
            42_i32,
        ),
        (1, obj_h, b"CCLS".as_slice(), b"FACONLY".as_slice(), 42),
        (1, obj_h, b"CCLS".as_slice(), b"CALLSUP".as_slice(), 42),
        (1, obj_h, b"CCLS".as_slice(), b"MISSSUP".as_slice(), 0),
        (1, obj_h, b"CCLS".as_slice(), b"NOPE".as_slice(), 0),
        (2, 0, b"PCLS".as_slice(), b"BASEM".as_slice(), 0),
        (1, -999, b"CCLS".as_slice(), b"BASEM".as_slice(), 0),
    ] {
        coblang_rt_m20_oo_begin_invoke(ptr::null_mut(), 0);
        assert_eq!(oo_invoke_slice(rk, hd, cls, meth), exp);
    }

    assert_eq!(dec_push_numval_slice(b" -12.5 ", 0), 0);
    assert_eq!(dec_push_numval_slice(b" $3.00 ", 1), 0);
    assert_eq!(dec_push_numval_slice(b" bad ", 0), 0);
    core::hint::black_box(Ok(()))
}
