//! Exhaustive unit and integration test suite for `crates/coblang-wasm` covering:
//! - [`coblang_wasm::wasm_binary`] (Core & Component headers, LEB128 bounds, all section kinds, ABI queries)
//! - [`coblang_wasm::wit_gen`] (all COBOL `HirType` -> WIT mappings, `01` groups, `OCCURS`, `ENTRY`, UDFs, errors)
//! - [`coblang_wasm::ts_bindgen`] (`.mjs` & `.d.ts` generation, identifier sanitization, filesystem error paths)
//! - [`coblang_wasm::component`] (`wasm-tools` discovery, WASI P2 adapter lookup, embed/new component packaging)
//! - [`coblang_wasm::playground_sdk`] & `bin/coblang-wasm.rs` (in-memory frontend SDK + CLI subcommands)

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, DataItemId, DigitCount, ExpansionId, FileId, LevelNumber,
    PointerByteWidth, ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId, SourceFormat,
    SourceSpan, SymbolId,
};
use coblang_diag::SymbolInterner;
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, FloatBinaryWidth, FloatDecimalWidth, HirAltEntrySpec,
    HirCondition, HirDataItem, HirFunction, HirInitialState, HirLoopKind, HirLoopTest, HirModule,
    HirOccursDim, HirOdoSlideMode, HirParagraph, HirParamLengthMode, HirParamOptionality,
    HirParamSource, HirPassingMode, HirPerformStyle, HirProcKind, HirProgram, HirProgramFormatting,
    HirRecursivity, HirScreenSpecialRegs, HirStmt, HirStorageSection, HirTruthValue, HirType,
    HirUsingParam, JustifiedSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_wasm::{
    ComponentAdapterFlavor, ComponentPackageSpec, JsGlueExportedEntry, JsGlueGenOptions,
    ProcessWasmComponentToolRunner, WasmArtifactFormat, WasmComponentToolExit,
    WasmComponentToolPort, WasmExternalKind, WasmFuncSignature, WasmSectionKind, WasmValType,
    WitDocumentOptions, coblang_wasm_check_source, coblang_wasm_emit_wit,
    coblang_wasm_inspect_layout_json, coblang_wasm_preprocess, collect_wasm_tools_cache_dirs,
    discover_wasi_p2_adapter, discover_wasm_tools, discover_wasm_tools_with_candidates,
    generate_js_ts_glue, generate_js_ts_glue_for_hir, generate_wit_for_hir,
    package_wasip2_component, render_hir_layout_json, run_coblang_wasm_cli,
    sanitize_cobol_ident_to_wit, validate_and_profile_wasm_bytes, validate_and_profile_wasm_file,
    write_js_ts_glue_files,
};

/// Appends a section `(id, payload)` onto `buf` with a single-byte LEB128 length.
///
/// # Arguments
///
/// * `buf` - Mutable WebAssembly binary buffer.
/// * `sec_id` - Section identifier (`0..=13`).
/// * `payload` - Raw section payload bytes (`len < 128`).
fn push_section(buf: &mut Vec<u8>, sec_id: u8, payload: &[u8]) {
    buf.push(sec_id);
    let len_byte = u8::try_from(payload.len()).unwrap_or(0);
    buf.push(len_byte);
    buf.extend_from_slice(payload);
}

/// Creates a unique scratch directory under `target/tmp/coblang-wasm-tests`.
///
/// # Arguments
///
/// * `tag` - Test-specific subdirectory suffix.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_scratch_dir(tag: &str) -> Result<PathBuf> {
    let base = std::env::temp_dir()
        .join("coblang-wasm-suite")
        .join(format!("{}-{tag}", std::process::id()));
    if base.exists() {
        let _ignored = fs::remove_dir_all(&base);
    }
    fs::create_dir_all(&base)?;
    Ok(base)
}

/// Constructs a dummy zero-length [`SourceSpan`].
const fn dummy_span() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    )
}

/// Constructs an empty [`HirProgram`] shell for synthetic WIT/JS edge-case unit tests.
///
/// # Arguments
///
/// * `name` - Program name symbol.
fn make_empty_hir_program(name: SymbolId) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(0),
        scope: ScopeId::new(0),
        name,
        formatting: HirProgramFormatting::default(),
        arithmetic_mode: coblang_hir::HirArithmeticMode::Native,
        perform_style: HirPerformStyle::IsoStack,
        segment_limit: 50,
        odo_slide: HirOdoSlideMode::FixedOffsets,
        recursivity: HirRecursivity::NonRecursive,
        initial_state: HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items: Vec::new(),
        table_init_values: BTreeMap::new(),
        pic_l_depending: BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
        comm_cds: Vec::new(),
        report_plans: Vec::new(),
        screen_plans: Vec::new(),
        screen_special_regs: HirScreenSpecialRegs::default(),
        using_params: Vec::new(),
        returning_item: None,
        entry_statements: Vec::new(),
        procedures: Vec::new(),
        fallthrough_limit_pid: None,
        declaratives: Vec::new(),
        nested: Vec::new(),
        span: dummy_span(),
    }
}

/// Builds a synthetic [`HirDataItem`] inside `HirStorageSection::Linkage`.
///
/// # Arguments
///
/// * `id` - Numeric item ID.
/// * `name` - Optional symbol handle.
/// * `ty` - Resolved [`HirType`].
const fn make_linkage_item(id: u32, name: Option<SymbolId>, ty: HirType) -> HirDataItem {
    let size = ty.static_byte_size();
    HirDataItem {
        id: DataItemId::new(id),
        scope: ScopeId::new(0),
        name,
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::Linkage,
        ty,
        byte_offset: ByteOffset::ZERO,
        total_byte_size: size,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: dummy_span(),
    }
}

/// Builds a required `BY REFERENCE` [`HirUsingParam`] pointing at `id`.
///
/// # Arguments
///
/// * `id` - Target `DataItemId` integer.
const fn make_using_param(id: u32) -> HirUsingParam {
    HirUsingParam {
        source: HirParamSource::Using,
        mode: HirPassingMode::ByReference,
        optionality: HirParamOptionality::Required,
        length_mode: HirParamLengthMode::Fixed,
        item: DataItemId::new(id),
        span: dummy_span(),
    }
}

/// Verifies `WasmValType`, `WasmExternalKind`, `WasmSectionKind`, and Core/Component binary parsing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_binary_valid_core_and_component_profiles() -> Result<()> {
    let all_opcodes = [
        (0x7F, WasmValType::I32, "i32"),
        (0x7E, WasmValType::I64, "i64"),
        (0x7D, WasmValType::F32, "f32"),
        (0x7C, WasmValType::F64, "f64"),
        (0x7B, WasmValType::V128, "v128"),
        (0x70, WasmValType::FuncRef, "funcref"),
        (0x6F, WasmValType::ExternRef, "externref"),
    ];
    for (op, expected, kw) in all_opcodes {
        assert_eq!(WasmValType::from_opcode(op), Some(expected));
        assert_eq!(expected.as_str(), kw);
    }
    assert_eq!(WasmValType::from_opcode(0x00), None);

    let sig = WasmFuncSignature {
        params: vec![WasmValType::I32, WasmValType::I64],
        results: vec![WasmValType::F64],
    };
    assert_eq!(sig.to_string(), "(i32, i64) -> (f64)");

    for b in 0..=4_u8 {
        assert!(WasmExternalKind::from_byte(b).is_some());
    }
    assert_eq!(WasmExternalKind::from_byte(9), None);

    for id in 0..=12_u8 {
        assert!(WasmSectionKind::from_core_id(id).is_some());
    }
    assert_eq!(WasmSectionKind::from_core_id(13), None);

    // Build a comprehensive Core Module containing all 13 section IDs (0..=12) & all 5 import kinds.
    let mut wasm = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    // Type section (1): 2 signatures: type 0 = (i32) -> (i32), type 1 = () -> ()
    push_section(&mut wasm, 1, &[2, 0x60, 1, 0x7F, 1, 0x7F, 0x60, 0, 0]);
    // Import section (2): Func, Table, 2x Memory (testing first-wins), Global, Tag
    let mut imp = vec![6];
    // 1. wasi_snapshot_preview1.proc_exit : Func(type 0)
    imp.extend_from_slice(b"\x16wasi_snapshot_preview1\x09proc_exit\x00\x00");
    // 2. env.tbl : Table(funcref, limits flag 0x01 initial=1 max=4)
    imp.extend_from_slice(b"\x03env\x03tbl\x01\x70\x01\x01\x04");
    // 3. env.mem0 : Memory(shared+max+memory64 flags=0x07, initial=2, max=16 with multi-byte u64 LEB)
    imp.extend_from_slice(b"\x03env\x04mem0\x02\x07\x82\x00\x90\x00");
    // 4. env.mem1 : Memory(no max flag=0x00, initial=1) -> exercises summary.memory.is_none() == false
    imp.extend_from_slice(b"\x03env\x04mem1\x02\x00\x01");
    // 5. env.g : Global(i32, mutable=1)
    imp.extend_from_slice(b"\x03env\x01g\x03\x7F\x01");
    // 6. env.t : Tag(attr=0, type=1)
    imp.extend_from_slice(b"\x03env\x01t\x04\x00\x01");
    push_section(&mut wasm, 2, &imp);

    // Function section (3): 1 defined function (func index 1 -> type 0), using 5-byte canonical-padded u32 LEB
    push_section(&mut wasm, 3, &[1, 0x80, 0x80, 0x80, 0x80, 0x00]);
    // Table (4), Memory (5), Global (6), Export (7), Start (8), Element (9), DataCount (12), Code (10), Data (11)
    push_section(&mut wasm, 4, &[0]);
    push_section(&mut wasm, 5, &[1, 0x00, 0x01]);
    push_section(&mut wasm, 6, &[0]);
    push_section(&mut wasm, 7, b"\x02\x04main\x00\x01\x06memory\x02\x00");
    push_section(&mut wasm, 8, &[1]);
    push_section(&mut wasm, 9, &[0]);
    push_section(&mut wasm, 12, &[0]);
    push_section(&mut wasm, 10, &[1, 4, 0, 0x20, 0, 0x0B]);
    push_section(&mut wasm, 11, &[0]);
    // Custom sections (0): "name", ".debug_info", and "producers"
    push_section(&mut wasm, 0, b"\x04name\x00");
    push_section(&mut wasm, 0, b"\x0B.debug_info\x01\x02");
    push_section(&mut wasm, 0, b"\x09producers\x00");

    let dir = make_scratch_dir("wasm_bin")?;
    let file_path = dir.join("rich.wasm");
    fs::write(&file_path, &wasm)?;
    let summary = validate_and_profile_wasm_file(&file_path)?;
    assert_eq!(summary.format, WasmArtifactFormat::CoreModule);
    assert!(summary.has_name_section);
    assert!(summary.has_dwarf_debug_info);
    assert!(summary.exports_symbol("main"));
    assert!(!summary.exports_symbol("missing"));
    assert!(summary.exported_func_signature("main").is_some());
    assert!(summary.exported_func_signature("memory").is_none());
    assert!(summary.exported_func_signature("missing").is_none());
    assert_eq!(summary.code_section_bytes(), 6);
    assert_eq!(summary.data_section_bytes(), 1);
    let mem = summary.memory.ok_or_else(|| CoblangError::InvalidCli {
        message: String::from("expected imported memory summary"),
    })?;
    assert_eq!(mem.initial_pages, 2);
    assert_eq!(mem.max_pages, Some(16));
    assert!(mem.shared && mem.memory64);

    // Defined Memory section when no imported memory precedes it (2 entries -> out_mem.is_none() true & false)
    let mut mem_mod = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    let mut mem_sec = vec![2, 0x00];
    // 10-byte valid u64 LEB128 for initial_pages = 1
    mem_sec.extend_from_slice(&[0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00]);
    mem_sec.extend_from_slice(&[0x01, 0x02, 0x08]);
    push_section(&mut mem_mod, 5, &mem_sec);
    let mem_sum = validate_and_profile_wasm_bytes("mem.wasm", &mem_mod)?;
    assert_eq!(mem_sum.memory.map(|m| m.initial_pages), Some(1));

    // WASI Preview 2 Component Model container
    let mut comp = Vec::from(b"\0asm\x0d\x00\x01\x00".as_slice());
    push_section(&mut comp, 1, &[0xAA, 0xBB]);
    let comp_sum = validate_and_profile_wasm_bytes("comp.wasm", &comp)?;
    assert_eq!(comp_sum.format, WasmArtifactFormat::ComponentModel);
    assert_eq!(comp_sum.sections.len(), 1);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies every malformed-binary error branch in `wasm_binary.rs`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm_binary_malformed_rejection_branches() {
    assert!(validate_and_profile_wasm_file(Path::new("/nonexistent/coblang/nope.wasm")).is_err());

    let mut u64_overflow_mod = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(
        &mut u64_overflow_mod,
        5,
        &[
            1, 0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02,
        ],
    );

    let bad_cases: Vec<(&str, Vec<u8>)> = vec![
        ("short-hdr", b"\0asm".to_vec()),
        ("bad-magic", b"NOPE\x01\x00\x00\x00".to_vec()),
        ("bad-ver", b"\0asm\x99\x00\x00\x00".to_vec()),
        ("eof-sec-len", b"\0asm\x01\x00\x00\x00\x01".to_vec()),
        (
            "trunc-payload",
            b"\0asm\x01\x00\x00\x00\x01\x05\x00".to_vec(),
        ),
        (
            "u32-leb-overflow",
            b"\0asm\x01\x00\x00\x00\x01\x80\x80\x80\x80\x10".to_vec(),
        ),
        ("u64-leb-overflow", u64_overflow_mod),
        (
            "bad-utf8-custom",
            b"\0asm\x01\x00\x00\x00\x00\x03\x02\xFF\xFE".to_vec(),
        ),
        ("bad-comp-sec", b"\0asm\x0d\x00\x01\x00\x0D\x00".to_vec()),
        ("bad-core-sec", b"\0asm\x01\x00\x00\x00\x0D\x00".to_vec()),
        (
            "bad-type-form",
            b"\0asm\x01\x00\x00\x00\x01\x02\x01\x5F".to_vec(),
        ),
        (
            "bad-param-valtype",
            b"\0asm\x01\x00\x00\x00\x01\x04\x01\x60\x01\x00".to_vec(),
        ),
        (
            "bad-res-valtype",
            b"\0asm\x01\x00\x00\x00\x01\x05\x01\x60\x00\x01\x00".to_vec(),
        ),
        (
            "bad-limits-flags",
            b"\0asm\x01\x00\x00\x00\x05\x03\x01\x08\x01".to_vec(),
        ),
        (
            "bad-import-kind",
            b"\0asm\x01\x00\x00\x00\x02\x06\x01\x01a\x01b\x09".to_vec(),
        ),
        (
            "bad-export-kind",
            b"\0asm\x01\x00\x00\x00\x07\x04\x01\x01f\x09".to_vec(),
        ),
        (
            "oob-export-func",
            b"\0asm\x01\x00\x00\x00\x07\x05\x01\x01f\x00\x05".to_vec(),
        ),
        (
            "oob-export-type",
            b"\0asm\x01\x00\x00\x00\x03\x02\x01\x09\x07\x05\x01\x01f\x00\x00".to_vec(),
        ),
    ];
    for (label, payload) in bad_cases {
        assert!(
            validate_and_profile_wasm_bytes(label, &payload).is_err(),
            "expected error on `{label}`"
        );
    }
}

/// Verifies COBOL `LINKAGE` -> `.wit` generation from full COBOL source across `ILP32` and `LP64`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wit_generator_from_cobol_source() -> Result<()> {
    assert_eq!(
        sanitize_cobol_ident_to_wit("CALC-TAX-2026")?,
        "calc-tax-2026"
    );
    assert_eq!(sanitize_cobol_ident_to_wit("2026_TAX---")?, "n2026-tax");
    assert_eq!(sanitize_cobol_ident_to_wit("RECORD")?, "%record");
    assert!(sanitize_cobol_ident_to_wit("---").is_err());

    let cobol_src = r#">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
FUNCTION-ID. ADD-RATES.
DATA DIVISION.
LINKAGE SECTION.
01 L-F32 USAGE COMP-1.
01 L-F64 USAGE COMP-2.
01 L-RET PIC S9(9)V99 COMP-3.
PROCEDURE DIVISION USING L-F32 L-F64 RETURNING L-RET.
    MOVE 12.34 TO L-RET.
    GOBACK.
END FUNCTION ADD-RATES.

IDENTIFICATION DIVISION.
PROGRAM-ID. PAYROLL-ENGINE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-FLAG PIC 9 VALUE 1.
LINKAGE SECTION.
01 LK-I8   PIC S9(2) COMP-5.
01 LK-U8   PIC 9(2) COMP-5.
01 LK-I16  PIC S9(4) COMP-5.
01 LK-U16  PIC 9(4) COMP-5.
01 LK-I32  PIC S9(9) COMP-5.
01 LK-U32  PIC 9(9) COMP-5.
01 LK-I64  PIC S9(18) COMP-5.
01 LK-U64  PIC 9(18) COMP-5.
01 LK-PTR  USAGE POINTER.
01 LK-UTF8 PIC U(16).
01 LK-NAT  PIC N(8).
01 LK-ZON  PIC S9(5)V99.
01 LK-GRP.
   05 GRP-CODE  PIC X(8).
   05 GRP-ALIAS REDEFINES GRP-CODE PIC 9(8).
   05 FILLER    PIC X(2).
   05 GRP-AMTS  PIC S9(7)V99 COMP-3 OCCURS 4 TIMES.
PROCEDURE DIVISION USING LK-I8 LK-U8 LK-I16 LK-U16 LK-I32 LK-U32 LK-I64 LK-U64 LK-PTR LK-UTF8 LK-NAT LK-ZON LK-GRP.
    ENTRY "ALT-IF-ENTRY" USING LK-I32.
    ENTRY "ALT-LOOP-ENTRY" USING LK-ZON.
    GOBACK.
END PROGRAM PAYROLL-ENGINE.
"#;
    let wit_32 = coblang_wasm_emit_wit(
        "payroll.cob",
        cobol_src,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
        &WitDocumentOptions::default(),
    )?;
    assert!(wit_32.contains("package coblang:generated@0.1.0;"));
    assert!(wit_32.contains("world payroll-engine {"));
    assert!(wit_32.contains("record fixed-decimal"));
    assert!(wit_32.contains("record lk-grp"));
    assert!(wit_32.contains("grp-amts: list<fixed-decimal>"));
    assert!(wit_32.contains("lk-ptr: u32"));
    assert!(wit_32.contains("export payroll-engine-decimal-text:"));
    assert!(wit_32.contains("export alt-if-entry:"));
    assert!(wit_32.contains("export alt-loop-entry:"));
    assert!(wit_32.contains("export add-rates:"));

    let opts_unversioned = WitDocumentOptions {
        package_name: String::from("acme:ledger"),
        package_version: None,
        world_name_override: Some(String::from("CUSTOM-WORLD")),
    };
    let wit_64 = coblang_wasm_emit_wit(
        "payroll.cob",
        cobol_src,
        SourceFormat::Free,
        PointerByteWidth::Bytes8,
        &opts_unversioned,
    )?;
    assert!(wit_64.contains("package acme:ledger;"));
    assert!(wit_64.contains("world custom-world {"));
    assert!(wit_64.contains("lk-ptr: u64"));
    Ok(())
}

/// Builds a synthetic 128-bit/float/bit [`HirFunction`] used by [`wit_generator_synthetic_hir_and_errors`].
///
/// # Arguments
///
/// * `interner` - Mutable symbol interner.
///
/// # Errors
///
/// Returns `Err(HirFunction))` when validation, decoding, or execution fails.
fn build_wide_synthetic_udf(interner: &mut SymbolInterner) -> Result<(SymbolId, HirFunction)> {
    let udf_sym = interner.intern("RECORD")?;
    let dup_sym = interner.intern("DUP-ARG")?;
    let mut udf_prog = make_empty_hir_program(udf_sym);
    let d34 = DigitCount::try_new(34)?;
    let sc0 = ScaleFactor::try_new(0)?;
    let mut empty_grp = make_linkage_item(
        1,
        None,
        HirType::Group {
            static_byte_len: 8,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
    );
    empty_grp.children = vec![DataItemId::new(2)];
    let mut redef_child = make_linkage_item(
        2,
        None,
        HirType::Alphanumeric {
            byte_len: 8,
            justified: JustifiedSpec::Left,
        },
    );
    redef_child.redefines = Some(DataItemId::new(1));

    let mut bit_tbl = make_linkage_item(3, None, HirType::Bit { bit_len: 16 });
    bit_tbl.dimensions.push(HirOccursDim {
        min: 2,
        max: 2,
        element_byte_stride: 2,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    });
    for (id, sym, ty) in [
        (0, None, empty_grp.ty.clone()),
        (
            4,
            Some(dup_sym),
            HirType::BinaryInt {
                byte_width: 16,
                digits: d34,
                scale: sc0,
                sign: Signedness::Signed,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
        ),
        (
            5,
            Some(dup_sym),
            HirType::BinaryInt {
                byte_width: 16,
                digits: d34,
                scale: sc0,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
        ),
        (
            6,
            Some(dup_sym),
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
        ),
        (
            7,
            None,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
        ),
    ] {
        if id != 0 {
            udf_prog.data_items.push(make_linkage_item(id, sym, ty));
        }
    }
    udf_prog.data_items.insert(0, empty_grp);
    udf_prog.data_items.insert(1, redef_child);
    udf_prog.data_items.insert(2, bit_tbl);
    udf_prog.using_params = [1, 3, 4, 5, 6].into_iter().map(make_using_param).collect();
    udf_prog.returning_item = Some(DataItemId::new(7));
    Ok((
        udf_sym,
        HirFunction {
            name: udf_sym,
            external_name: udf_sym,
            body: udf_prog,
        },
    ))
}

/// Verifies synthetic `int128`/`uint128`, nested `AltEntry`, deduplication, and WIT error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wit_generator_synthetic_hir_and_errors() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let (udf_sym, fn_unit) = build_wide_synthetic_udf(&mut interner)?;
    let nested_entry_sym = interner.intern("NESTED-SYNTH-ENTRY")?;
    let loop_entry_sym = interner.intern("LOOP-SYNTH-ENTRY")?;
    let mut host_prog = make_empty_hir_program(interner.intern("SYNTH-HOST")?);
    host_prog.entry_statements = vec![
        HirStmt::If {
            cond: HirCondition::BoolConst(HirTruthValue::True),
            then_body: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                entry_name: nested_entry_sym,
                using_params: Vec::new(),
                span: dummy_span(),
            }))],
            else_body: Vec::new(),
            span: dummy_span(),
        },
        HirStmt::Loop {
            kind: HirLoopKind::UserPerform,
            test_before: HirLoopTest::Before,
            until: HirCondition::BoolConst(HirTruthValue::True),
            body: vec![HirStmt::Sentence {
                body: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                    entry_name: loop_entry_sym,
                    using_params: Vec::new(),
                    span: dummy_span(),
                }))],
                span: dummy_span(),
            }],
            cycle_step: Vec::new(),
            span: dummy_span(),
        },
    ];

    let udf_only_hir = ResolvedHirModule(HirModule {
        pointer_width: PointerByteWidth::Bytes4,
        functions: vec![fn_unit.clone()],
        ..HirModule::default()
    });
    assert!(
        generate_wit_for_hir(&udf_only_hir, &interner, &WitDocumentOptions::default())?
            .contains("world %record {")
    );

    let synth_hir = ResolvedHirModule(HirModule {
        pointer_width: PointerByteWidth::Bytes4,
        programs: vec![host_prog],
        functions: vec![fn_unit.clone(), fn_unit.clone(), fn_unit],
        ..HirModule::default()
    });
    let synth_wit = generate_wit_for_hir(&synth_hir, &interner, &WitDocumentOptions::default())?;
    for expected in [
        "world synth-host {",
        "export nested-synth-entry:",
        "export loop-synth-entry:",
        "record int128",
        "record uint128",
        "raw-bytes: list<u8>",
        "dup-arg-2: uint128",
        "dup-arg-3: f64",
        "export record-2:",
        "export record-3:",
    ] {
        assert!(synth_wit.contains(expected));
    }

    for bad_pkg in ["nopkg", ":emptyns", "emptyname:"] {
        let bad_opts = WitDocumentOptions {
            package_name: String::from(bad_pkg),
            ..WitDocumentOptions::default()
        };
        assert!(generate_wit_for_hir(&synth_hir, &interner, &bad_opts).is_err());
    }
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule::default()),
            &interner,
            &WitDocumentOptions::default()
        )
        .is_err()
    );
    let mut broken_prog = make_empty_hir_program(udf_sym);
    broken_prog.using_params = vec![make_using_param(999)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![broken_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default()
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `.mjs` and `.d.ts` generation, identifier sanitization, and filesystem error handling.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ts_bindgen_generation_and_io_branches() -> Result<()> {
    assert!(generate_js_ts_glue(&JsGlueGenOptions::for_stem("   ")).is_err());

    let mut interner = SymbolInterner::default();
    let digit_sym = interner.intern("2026-CALC")?;
    let punct_sym = SymbolId::new(9999);
    let empty_sym = interner.intern("")?;
    let collide1 = interner.intern("RUN_MAIN")?;
    let collide2 = interner.intern("RUN__MAIN")?;

    let mut p1 = make_empty_hir_program(digit_sym);
    p1.entry_statements = vec![
        HirStmt::If {
            cond: HirCondition::BoolConst(HirTruthValue::True),
            then_body: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                entry_name: collide1,
                using_params: vec![make_using_param(1)],
                span: dummy_span(),
            }))],
            else_body: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                entry_name: empty_sym,
                using_params: Vec::new(),
                span: dummy_span(),
            }))],
            span: dummy_span(),
        },
        HirStmt::Loop {
            kind: HirLoopKind::UserPerform,
            test_before: HirLoopTest::Before,
            until: HirCondition::BoolConst(HirTruthValue::True),
            body: vec![
                HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                    entry_name: collide2,
                    using_params: Vec::new(),
                    span: dummy_span(),
                })),
                HirStmt::AltEntry(Box::new(HirAltEntrySpec {
                    entry_name: collide1,
                    using_params: Vec::new(),
                    span: dummy_span(),
                })),
                HirStmt::SetLastExceptionOff { span: dummy_span() },
            ],
            cycle_step: Vec::new(),
            span: dummy_span(),
        },
    ];
    p1.procedures.push(HirParagraph {
        id: ProcedureId::new(0),
        name: digit_sym,
        kind: HirProcKind::Paragraph,
        segment_priority: 0,
        section_end: ProcedureId::new(0),
        statements: vec![HirStmt::AltEntry(Box::new(HirAltEntrySpec {
            entry_name: interner.intern("---")?,
            using_params: Vec::new(),
            span: dummy_span(),
        }))],
        span: dummy_span(),
    });

    let udf = HirFunction {
        name: punct_sym,
        external_name: punct_sym,
        body: make_empty_hir_program(punct_sym),
    };
    let hir = ResolvedHirModule(HirModule {
        pointer_width: PointerByteWidth::Bytes4,
        programs: vec![p1.clone(), p1],
        functions: vec![udf.clone(), udf],
        ..HirModule::default()
    });

    let glue = generate_js_ts_glue_for_hir(&hir, &interner, "ledger", true)?;
    assert_eq!(glue.mjs_filename, "ledger.mjs");
    assert_eq!(glue.dts_filename, "ledger.d.ts");
    assert!(glue.mjs_source.contains("wizerInitialize()"));
    assert!(glue.mjs_source.contains("call2026Calc("));
    assert!(glue.mjs_source.contains("runMain2(arg0)"));
    assert!(glue.mjs_source.contains("runMain3()"));
    assert!(glue.mjs_source.contains("cobolEntry()"));
    assert!(glue.dts_source.contains("wizerInitialize(): void;"));

    let mut plain_opts = JsGlueGenOptions::for_stem("plain");
    plain_opts.exported_entries.push(JsGlueExportedEntry {
        wasm_export_name: String::from("HELLO"),
        js_method_name: String::from("hello"),
        arity: 0,
    });
    let plain_glue = generate_js_ts_glue(&plain_opts)?;
    assert!(!plain_glue.mjs_source.contains("wizerInitialize()"));

    let dir = make_scratch_dir("ts_glue")?;
    let (mjs_p, dts_p) = write_js_ts_glue_files(&plain_glue, &dir.join("nested"))?;
    assert!(mjs_p.is_file() && dts_p.is_file());

    // Error branch 1: output_dir is inside an existing regular file
    let blocker = dir.join("blocker_file");
    fs::write(&blocker, b"x")?;
    assert!(write_js_ts_glue_files(&plain_glue, &blocker.join("sub")).is_err());

    // Error branch 2: <stem>.mjs is an existing directory
    let dir_mjs = dir.join("err_mjs");
    fs::create_dir_all(dir_mjs.join("plain.mjs"))?;
    assert!(write_js_ts_glue_files(&plain_glue, &dir_mjs).is_err());

    // Error branch 3: <stem>.d.ts is an existing directory
    let dir_dts = dir.join("err_dts");
    fs::create_dir_all(dir_dts.join("plain.d.ts"))?;
    assert!(write_js_ts_glue_files(&plain_glue, &dir_dts).is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies 100% `TSDoc`/`JSDoc` emission plus JS identifier and WASM export validation/escaping.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ts_bindgen_validation_escaping_and_tsdoc() -> Result<()> {
    for bad_js in ["", "1bad", "bad-name"] {
        let mut opts = JsGlueGenOptions::for_stem("v");
        opts.exported_entries.push(JsGlueExportedEntry {
            wasm_export_name: String::from("OK_EXP"),
            js_method_name: String::from(bad_js),
            arity: 0,
        });
        assert!(generate_js_ts_glue(&opts).is_err());
    }
    for bad_wasm in ["   ", "BAD\0EXP"] {
        let mut opts = JsGlueGenOptions::for_stem("v");
        opts.exported_entries.push(JsGlueExportedEntry {
            wasm_export_name: String::from(bad_wasm),
            js_method_name: String::from("_$valid9"),
            arity: 1,
        });
        assert!(generate_js_ts_glue(&opts).is_err());
    }

    let mut esc_opts = JsGlueGenOptions::for_stem("escaped");
    esc_opts.default_wasm_filename = String::from("dir\\q\"a\nb\rc\t.wasm");
    esc_opts.exported_entries.push(JsGlueExportedEntry {
        wasm_export_name: String::from("EXP\\\"1\n\r\t"),
        js_method_name: String::from("$escapedEntry_1"),
        arity: 2,
    });
    let esc_glue = generate_js_ts_glue(&esc_opts)?;
    assert!(esc_glue.mjs_source.contains("@fileoverview"));
    assert!(
        esc_glue
            .mjs_source
            .contains("dir\\\\q\\\"a\\nb\\rc\\t.wasm")
    );
    assert!(esc_glue.dts_source.contains("@fileoverview"));
    assert!(
        esc_glue
            .dts_source
            .contains("export type CoblangGuestPtr =")
    );
    assert!(
        esc_glue
            .dts_source
            .contains("export interface CoblangWasmExports")
    );
    assert!(esc_glue.dts_source.contains("vfs?: MemoryVfs | undefined;"));
    assert!(esc_glue.dts_source.contains("@param arg0 -"));
    assert!(
        esc_glue
            .dts_source
            .contains("@returns Signed 32-bit `RETURN-CODE`.")
    );
    Ok(())
}

/// Verifies strict `tsc` (`--exactOptionalPropertyTypes --noUncheckedIndexedAccess --checkJs`)
/// and 100.00% `node --test --experimental-test-coverage` line/branch/function coverage on generated `.mjs`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ts_bindgen_strict_tsc_and_node_100_coverage() -> Result<()> {
    let mut cov_opts = JsGlueGenOptions::for_stem("cov_sample");
    cov_opts.has_wizer_initialize = true;
    cov_opts.exported_entries.push(JsGlueExportedEntry {
        wasm_export_name: String::from("CALC_TAX"),
        js_method_name: String::from("calcTax"),
        arity: 1,
    });
    let cov_glue = generate_js_ts_glue(&cov_opts)?;
    let dir = make_scratch_dir("ts_cov")?;
    let (mjs_p, _dts_p) = write_js_ts_glue_files(&cov_glue, &dir)?;
    let standalone_mjs = dir.join("cov_sample_standalone.mjs");
    fs::copy(&mjs_p, &standalone_mjs)?;
    let consumer_ts = dir.join("consumer.ts");
    fs::write(
        &consumer_ts,
        "import { MemoryVfs, instantiateCoblangModule, type CoblangInstantiateOptions, type CoblangGuestPtr } from \"./cov_sample.js\";\n\
         export async function useGlue(src: Uint8Array): Promise<number> {\n\
           const opts: CoblangInstantiateOptions = { vfs: new MemoryVfs(), args: undefined, env: { K: \"1\", U: undefined } };\n\
           const inst = await instantiateCoblangModule(src, opts);\n\
           const p: CoblangGuestPtr = inst.alloc(8);\n\
           const rc = inst.calcTax(p);\n\
           inst.dealloc(p, 8);\n\
           return rc;\n\
         }\n",
    )?;

    if Command::new("tsc").arg("--version").output().is_ok() {
        let tsc_out = Command::new("tsc")
            .args([
                "--noEmit",
                "--strict",
                "--exactOptionalPropertyTypes",
                "--noUncheckedIndexedAccess",
                "--allowJs",
                "--checkJs",
                "--target",
                "es2022",
                "--module",
                "node16",
                "--moduleResolution",
                "node16",
            ])
            .arg(&standalone_mjs)
            .arg(&consumer_ts)
            .output()?;
        assert!(tsc_out.status.success());
    }

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let harness_mjs = repo_root.join("scripts/test_wasm_js_glue.mjs");
    if Command::new("node").arg("--version").output().is_ok() {
        let node_out = Command::new("node")
            .env("COBLANG_TEST_GLUE_MJS", &standalone_mjs)
            .args([
                "--test",
                "--experimental-test-coverage",
                "--test-coverage-lines=100",
                "--test-coverage-branches=100",
                "--test-coverage-functions=100",
                "--test-coverage-exclude=**/test_wasm_js_glue.mjs",
            ])
            .arg(&harness_mjs)
            .output()?;
        assert!(node_out.status.success());
    }

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Mock [`WasmComponentToolPort`] recording invocations and returning scripted [`WasmComponentToolExit`]s.
struct ScriptedComponentRunner {
    /// Queued outcomes popped in FIFO order (`Ok(exit)` or `Err`).
    outcomes: RefCell<Vec<Result<WasmComponentToolExit>>>,
    /// Recorded argument vectors from each `run_wasm_tools` call.
    recorded_args: RefCell<Vec<Vec<OsString>>>,
}

impl ScriptedComponentRunner {
    /// Constructs a [`ScriptedComponentRunner`] with `outcomes`.
    ///
    /// # Arguments
    ///
    /// * `outcomes` - Ordered scripted results.
    const fn new(outcomes: Vec<Result<WasmComponentToolExit>>) -> Self {
        Self {
            outcomes: RefCell::new(outcomes),
            recorded_args: RefCell::new(Vec::new()),
        }
    }
}

impl WasmComponentToolPort for ScriptedComponentRunner {
    /// Records `args` and pops the next scripted [`WasmComponentToolExit`].
    ///
    /// # Arguments
    ///
    /// * `_bin` - Ignored `wasm-tools` executable path.
    /// * `args` - Recorded CLI arguments.
    fn run_wasm_tools(&self, _bin: &Path, args: &[OsString]) -> Result<WasmComponentToolExit> {
        self.recorded_args.borrow_mut().push(args.to_vec());
        let mut queue = self.outcomes.borrow_mut();
        if queue.is_empty() {
            Ok(WasmComponentToolExit {
                status_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        } else {
            queue.remove(0)
        }
    }
}

/// Verifies `component.rs` `wasm-tools` discovery, adapter lookup, and `ProcessWasmComponentToolRunner`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn component_packager_discovery_branches() -> Result<()> {
    assert_eq!(
        ComponentAdapterFlavor::Command.canonical_filename(),
        "wasi_snapshot_preview1.command.wasm"
    );
    assert_eq!(
        ComponentAdapterFlavor::Reactor.canonical_filename(),
        "wasi_snapshot_preview1.reactor.wasm"
    );

    let bin_exe = Path::new(env!("CARGO_BIN_EXE_coblang-wasm"));
    let proc_runner = ProcessWasmComponentToolRunner;
    let ver_exit = proc_runner.run_wasm_tools(bin_exe, &[OsString::from("--version")])?;
    assert_eq!(ver_exit.status_code, Some(0));
    assert!(ver_exit.stdout.contains("coblang-wasm"));
    assert!(
        proc_runner
            .run_wasm_tools(Path::new("/nonexistent/coblang/wasm-tools"), &[])
            .is_err()
    );

    let dir = make_scratch_dir("component_disc")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let env_tool = dir.join("env-wasm-tools");
    fs::write(&env_tool, b"stub")?;
    let exe_dir = dir.join("win_bin");
    fs::create_dir_all(&exe_dir)?;
    fs::write(exe_dir.join("wasm-tools.exe"), b"stub")?;

    assert_eq!(discover_wasm_tools(Some(&fake_tool))?, fake_tool);
    assert!(discover_wasm_tools(Some(&dir.join("missing-tool"))).is_err());
    let _ignored = discover_wasm_tools(None);
    assert_eq!(
        discover_wasm_tools_with_candidates(None, Some(&env_tool), &[])?,
        env_tool
    );
    assert_eq!(
        discover_wasm_tools_with_candidates(
            None,
            Some(&dir.join("missing-env")),
            std::slice::from_ref(&dir)
        )?,
        fake_tool
    );
    assert_eq!(
        discover_wasm_tools_with_candidates(None, None, &[exe_dir])?,
        dir.join("win_bin").join("wasm-tools.exe")
    );
    assert!(discover_wasm_tools_with_candidates(None, None, &[dir.join("empty")]).is_err());

    let nested_tools_sub = dir.join(".wasm-cache").join("wasm-tools").join("v1");
    fs::create_dir_all(&nested_tools_sub)?;
    assert_eq!(collect_wasm_tools_cache_dirs(&[]).len(), 2);
    assert!(collect_wasm_tools_cache_dirs(&[dir.as_path()]).contains(&nested_tools_sub));

    let sysroot = dir.join("sysroot");
    let adapter_dir = sysroot
        .join("lib")
        .join("coblang")
        .join("wasm32-wasip2")
        .join("adapters");
    fs::create_dir_all(&adapter_dir)?;
    let cmd_adapter = adapter_dir.join(ComponentAdapterFlavor::Command.canonical_filename());
    fs::write(&cmd_adapter, b"\0asm\x01\x00\x00\x00")?;

    assert_eq!(
        discover_wasi_p2_adapter(ComponentAdapterFlavor::Command, Some(&cmd_adapter), None)?,
        cmd_adapter
    );
    assert!(
        discover_wasi_p2_adapter(
            ComponentAdapterFlavor::Command,
            Some(&dir.join("nope.wasm")),
            None
        )
        .is_err()
    );
    assert_eq!(
        discover_wasi_p2_adapter(ComponentAdapterFlavor::Command, None, Some(&sysroot))?,
        cmd_adapter
    );
    assert!(
        discover_wasi_p2_adapter(ComponentAdapterFlavor::Reactor, None, Some(&sysroot)).is_err()
    );
    assert!(discover_wasi_p2_adapter(ComponentAdapterFlavor::Reactor, None, None).is_err());
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `package_wasip2_component` pass-through, `wit-embed`, `component-new`, and failure cleanup stages.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn component_packager_pipeline_stages() -> Result<()> {
    let dir = make_scratch_dir("component_pipe")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let sysroot = dir.join("sysroot");
    let adapter_dir = sysroot.join("lib/coblang/wasm32-wasip2/adapters");
    fs::create_dir_all(&adapter_dir)?;
    let cmd_adapter = adapter_dir.join(ComponentAdapterFlavor::Command.canonical_filename());
    fs::write(&cmd_adapter, b"\0asm\x01\x00\x00\x00")?;
    let reactor_adapter = adapter_dir.join(ComponentAdapterFlavor::Reactor.canonical_filename());
    fs::write(&reactor_adapter, b"\0asm\x01\x00\x00\x00")?;

    let comp_in = dir.join("already_comp.wasm");
    fs::write(&comp_in, b"\0asm\x0d\x00\x01\x00")?;
    let comp_out = dir.join("copied_comp.wasm");
    let mut passthrough_spec = ComponentPackageSpec {
        core_wasm_path: comp_in.clone(),
        output_component_path: comp_in.clone(),
        wit_path: None,
        wit_world: None,
        adapter_flavor: ComponentAdapterFlavor::Command,
        explicit_adapter_path: None,
        explicit_wasm_tools_bin: Some(fake_tool.clone()),
        wasm_sysroot_dir: Some(sysroot.clone()),
    };
    let noop = ScriptedComponentRunner::new(Vec::new());
    assert_eq!(package_wasip2_component(&passthrough_spec, &noop)?, comp_in);
    passthrough_spec.output_component_path = comp_out.clone();
    assert_eq!(
        package_wasip2_component(&passthrough_spec, &noop)?,
        comp_out
    );

    let mut wasi_core = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(&mut wasi_core, 1, &[1, 0x60, 0, 0]);
    push_section(
        &mut wasi_core,
        2,
        b"\x01\x16wasi_snapshot_preview1\x0Bsched_yield\x00\x00",
    );
    let wasi_core_path = dir.join("wasi_core.wasm");
    fs::write(&wasi_core_path, &wasi_core)?;
    let wit_path = dir.join("prog.wit");
    fs::write(
        &wit_path,
        b"package coblang:generated@0.1.0;\nworld demo {}\n",
    )?;
    let built_comp = dir.join("built.component.wasm");

    let ok_exit = WasmComponentToolExit {
        status_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let fail_exit = WasmComponentToolExit {
        status_code: Some(1),
        stdout: String::new(),
        stderr: String::from("err"),
    };
    let full_spec = ComponentPackageSpec {
        core_wasm_path: wasi_core_path,
        output_component_path: built_comp.clone(),
        wit_path: Some(wit_path.clone()),
        wit_world: Some(String::from("demo")),
        adapter_flavor: ComponentAdapterFlavor::Command,
        explicit_adapter_path: None,
        explicit_wasm_tools_bin: Some(fake_tool),
        wasm_sysroot_dir: Some(sysroot),
    };
    let runner_ok = ScriptedComponentRunner::new(vec![Ok(ok_exit.clone()), Ok(ok_exit.clone())]);
    assert_eq!(
        package_wasip2_component(&full_spec, &runner_ok)?,
        built_comp
    );
    assert_eq!(runner_ok.recorded_args.borrow().len(), 2);

    verify_hybrid_wasip2_core_reactor_selection(&dir, &wasi_core, &full_spec, &ok_exit)?;
    passthrough_spec.wit_path = Some(wit_path);
    let _ignored = package_wasip2_component(
        &passthrough_spec,
        &ScriptedComponentRunner::new(vec![Ok(ok_exit.clone()), Ok(ok_exit.clone())]),
    )?;
    assert!(
        package_wasip2_component(
            &full_spec,
            &ScriptedComponentRunner::new(vec![Ok(fail_exit.clone())])
        )
        .is_err()
    );
    assert!(
        package_wasip2_component(
            &full_spec,
            &ScriptedComponentRunner::new(vec![Ok(ok_exit), Ok(fail_exit)])
        )
        .is_err()
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `package_wasip2_component` selects the reactor adapter when a hybrid `WASIp2` core module
/// already exports `wasi:cli/run@0.2.*#run`.
///
/// # Arguments
///
/// * `dir` - Temporary test directory.
/// * `wasi_core` - Baseline `WASIp1`-importing core module bytes.
/// * `full_spec` - Baseline [`ComponentPackageSpec`].
/// * `ok_exit` - Scripted `0`-exit tool output.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `package_wasip2_component` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_hybrid_wasip2_core_reactor_selection(
    dir: &Path,
    wasi_core: &[u8],
    full_spec: &ComponentPackageSpec,
    ok_exit: &WasmComponentToolExit,
) -> Result<()> {
    let mut hybrid_p2_core = wasi_core.to_vec();
    push_section(&mut hybrid_p2_core, 3, &[1, 0]);
    push_section(
        &mut hybrid_p2_core,
        7,
        b"\x01\x17wasi:cli/run@0.2.12#run\x00\x01",
    );
    push_section(&mut hybrid_p2_core, 10, &[1, 2, 0, 0x0B]);
    let hybrid_p2_path = dir.join("hybrid_p2.wasm");
    fs::write(&hybrid_p2_path, &hybrid_p2_core)?;
    let hybrid_spec = ComponentPackageSpec {
        core_wasm_path: hybrid_p2_path,
        wit_path: None,
        wit_world: None,
        ..full_spec.clone()
    };
    let hybrid_runner = ScriptedComponentRunner::new(vec![Ok(ok_exit.clone())]);
    let _ignored = package_wasip2_component(&hybrid_spec, &hybrid_runner)?;
    assert!(
        hybrid_runner
            .recorded_args
            .borrow()
            .first()
            .is_some_and(|row| row
                .iter()
                .any(|a| a.to_string_lossy().contains("reactor.wasm")))
    );
    Ok(())
}

/// Verifies `package_wasip2_component` pure-core (non-WASI) wrapping and explicit adapter override branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn component_packager_pure_core_and_explicit_adapter_branches() -> Result<()> {
    let dir = make_scratch_dir("component_pure")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let cmd_adapter = dir.join("custom_adapter.wasm");
    fs::write(&cmd_adapter, b"\0asm\x01\x00\x00\x00")?;
    let wit_path = dir.join("prog.wit");
    fs::write(
        &wit_path,
        b"package coblang:generated@0.1.0;\nworld demo {}\n",
    )?;
    let ok_exit = WasmComponentToolExit {
        status_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let pure_core_path = dir.join("pure_core.wasm");
    fs::write(&pure_core_path, b"\0asm\x01\x00\x00\x00")?;
    let mut pure_spec = ComponentPackageSpec {
        core_wasm_path: pure_core_path,
        output_component_path: dir.join("pure.component.wasm"),
        wit_path: Some(wit_path),
        wit_world: None,
        adapter_flavor: ComponentAdapterFlavor::Reactor,
        explicit_adapter_path: None,
        explicit_wasm_tools_bin: Some(fake_tool),
        wasm_sysroot_dir: None,
    };
    let _ignored = package_wasip2_component(
        &pure_spec,
        &ScriptedComponentRunner::new(vec![Ok(ok_exit.clone()), Ok(ok_exit.clone())]),
    )?;
    pure_spec.wit_path = None;
    pure_spec.explicit_adapter_path = Some(cmd_adapter);
    let _ignored =
        package_wasip2_component(&pure_spec, &ScriptedComponentRunner::new(vec![Ok(ok_exit)]))?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Multi-unit COBOL sample exercising `INTERFACE-ID`, `CLASS-ID`, `FUNCTION-ID`, `PROGRAM-ID`, nested subprograms, and all storage sections.
const MULTI_UNIT_COBOL_SAMPLE: &str = ">>SOURCE FORMAT IS FREE\n\
IDENTIFICATION DIVISION.\n\
INTERFACE-ID. I-PRINTABLE.\n\
PROCEDURE DIVISION.\n\
END INTERFACE I-PRINTABLE.\n\
\n\
IDENTIFICATION DIVISION.\n\
CLASS-ID. C-ACCOUNT.\n\
OBJECT.\n\
PROCEDURE DIVISION.\n\
END OBJECT.\n\
END CLASS C-ACCOUNT.\n\
\n\
IDENTIFICATION DIVISION.\n\
FUNCTION-ID. FN-DOUBLE.\n\
DATA DIVISION.\n\
LINKAGE SECTION.\n\
01 L-IN PIC S9(9) COMP-5.\n\
01 L-OUT PIC S9(9) COMP-5.\n\
PROCEDURE DIVISION USING L-IN RETURNING L-OUT.\n\
    COMPUTE L-OUT = L-IN * 2.\n\
    GOBACK.\n\
END FUNCTION FN-DOUBLE.\n\
\n\
IDENTIFICATION DIVISION.\n\
PROGRAM-ID. OUTER-PROG.\n\
ENVIRONMENT DIVISION.\n\
INPUT-OUTPUT SECTION.\n\
FILE-CONTROL.\n\
    SELECT F-LOG ASSIGN TO \"log.dat\".\n\
DATA DIVISION.\n\
FILE SECTION.\n\
FD F-LOG.\n\
01 F-REC PIC X(16).\n\
WORKING-STORAGE SECTION.\n\
78 K-LIMIT VALUE 42.\n\
01 WS-EXT PIC X(8) IS EXTERNAL.\n\
01 WS-GLOB PIC X(8) IS GLOBAL.\n\
01 FILLER PIC X(4).\n\
01 BS-REC PIC X(8) BASED.\n\
LOCAL-STORAGE SECTION.\n\
01 LS-TMP PIC S9(4) COMP-5.\n\
LINKAGE SECTION.\n\
01 LK-PTR USAGE POINTER.\n\
PROCEDURE DIVISION USING LK-PTR.\n\
    GOBACK.\n\
\n\
IDENTIFICATION DIVISION.\n\
PROGRAM-ID. INNER-CHILD.\n\
DATA DIVISION.\n\
WORKING-STORAGE SECTION.\n\
01 CHILD-OWN PIC X(4).\n\
PROCEDURE DIVISION.\n\
    MOVE \"ABCD\" TO WS-GLOB.\n\
    GOBACK.\n\
END PROGRAM INNER-CHILD.\n\
END PROGRAM OUTER-PROG.\n";

/// Verifies `playground_sdk.rs` in-memory compiler frontend APIs and JSON layout rendering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn playground_sdk_in_memory_apis() -> Result<()> {
    let check_rep = coblang_wasm_check_source(
        "multi.cob",
        MULTI_UNIT_COBOL_SAMPLE,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    )?;
    assert!(
        check_rep.ok,
        "unexpected diagnostics: {}",
        check_rep.rendered_diagnostics
    );
    assert_eq!(check_rep.unit_names.len(), 4);

    let layout_32 = coblang_wasm_inspect_layout_json(
        "multi.cob",
        MULTI_UNIT_COBOL_SAMPLE,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    )?;
    for expected in [
        "\"pointer_width_bytes\": 4",
        "\"section\": \"FILE\"",
        "\"section\": \"WORKING-STORAGE\"",
        "\"section\": \"EXTERNAL-WORKING-STORAGE\"",
        "\"section\": \"GLOBAL-WORKING-STORAGE\"",
        "\"section\": \"BASED\"",
        "\"section\": \"LOCAL-STORAGE\"",
        "\"section\": \"LINKAGE\"",
        "\"name\": \"FILLER\"",
    ] {
        assert!(layout_32.contains(expected));
    }

    let mut esc_interner = SymbolInterner::default();
    let bs_sym = esc_interner.intern("BS\"\\\x07PROG")?;
    let mut bs_prog = make_empty_hir_program(bs_sym);
    let mut const_item = make_linkage_item(
        1,
        Some(esc_interner.intern("K-CONST")?),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
    );
    const_item.section = HirStorageSection::CompileTimeConstant;
    bs_prog.data_items.push(const_item);
    let bs_json = render_hir_layout_json(
        &ResolvedHirModule(HirModule {
            programs: vec![bs_prog],
            ..HirModule::default()
        }),
        &esc_interner,
    );
    assert!(bs_json.contains("\\\"") && bs_json.contains("\\\\") && bs_json.contains("\\u0007"));
    assert!(bs_json.contains("\"section\": \"CONSTANT\""));

    assert!(
        coblang_wasm_preprocess(
            "multi.cob",
            MULTI_UNIT_COBOL_SAMPLE,
            SourceFormat::Free,
            PointerByteWidth::Bytes8,
        )?
        .contains("#line 1 \"multi.cob\"")
    );
    assert!(
        coblang_wasm_preprocess(
            "bad_cdf.cob",
            ">>SOURCE FORMAT IS FREE\n>>IF UNDEFINED_CDF_EXPR =\n",
            SourceFormat::Free,
            PointerByteWidth::Bytes4,
        )
        .is_err()
    );
    let syn_err_src = ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID.\n";
    assert!(
        !coblang_wasm_check_source(
            "s.cob",
            syn_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4
        )?
        .ok
    );
    assert!(
        coblang_wasm_inspect_layout_json(
            "s.cob",
            syn_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `run_coblang_wasm_cli` across all subcommands and executes the `coblang-wasm` binary.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn playground_sdk_cli_subcommands_and_binary() -> Result<()> {
    let sema_err_src = ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. SEMA-BAD.\nPROCEDURE DIVISION.\n    MOVE NO-SUCH-VAR TO ALSO-MISSING.\n";
    assert!(
        !coblang_wasm_check_source(
            "e.cob",
            sema_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4
        )?
        .ok
    );
    assert!(
        coblang_wasm_emit_wit(
            "e.cob",
            sema_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let dir = make_scratch_dir("cli")?;
    let valid_cob = dir.join("valid.cob");
    fs::write(
        &valid_cob,
        ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. CLI-DEMO.\nDATA DIVISION.\nLINKAGE SECTION.\n01 L-A PIC S9(9) COMP-5.\nPROCEDURE DIVISION USING L-A.\n    GOBACK.\n",
    )?;
    let bad_cob = dir.join("bad.cob");
    fs::write(&bad_cob, sema_err_src)?;

    let bomb_cob = dir.join("bomb.cob");
    fs::write(
        &bomb_cob,
        format!(
            ">>SOURCE FORMAT IS FREE\nREPLACE ==A== BY ==A A A A A A A A A A==.\n{}A.\n",
            "REPLACE ALSO ==A== BY ==A A A A A A A A A A==.\n".repeat(5)
        ),
    )?;
    let wasm_ok = dir.join("ok.wasm");
    fs::write(&wasm_ok, b"\0asm\x01\x00\x00\x00")?;
    let wasm_bad = dir.join("bad.wasm");
    fs::write(&wasm_bad, b"NOPE")?;

    let run_cli = |argv: &[&str]| -> i32 {
        let owned: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        run_coblang_wasm_cli(&owned, &mut out, &mut err)
    };

    for (argv, expected) in [
        (&[][..], 2),
        (&["--help"][..], 0),
        (&["--version"][..], 0),
        (&["bogus-cmd"][..], 2),
        (&["check"][..], 2),
        (&["check", "--unknown-flag", "x.cob"][..], 2),
        (&["emit-wit", "-o"][..], 2),
        (&["check", "/nonexistent/coblang/nope.cob"][..], 1),
        (&["inspect-wasm"][..], 2),
    ] {
        assert_eq!(run_cli(argv), expected);
    }

    let v_str = valid_cob.to_string_lossy().into_owned();
    let b_str = bad_cob.to_string_lossy().into_owned();
    let bomb_str = bomb_cob.to_string_lossy().into_owned();
    let out_i = dir.join("out.i").to_string_lossy().into_owned();
    let dir_s = dir.to_string_lossy().into_owned();
    let glue_dir = dir.join("glue_out").to_string_lossy().into_owned();

    assert_eq!(run_cli(&["check", "--free", "--ilp32", &v_str]), 0);
    assert_eq!(run_cli(&["check", "--fixed", "--lp64", &b_str]), 1);
    assert_eq!(run_cli(&["check", "--free", &bomb_str]), 1);
    assert_eq!(run_cli(&["preprocess", &v_str]), 0);
    assert_eq!(run_cli(&["preprocess", "-o", &out_i, &v_str]), 0);
    assert_eq!(run_cli(&["preprocess", "-o", &dir_s, &v_str]), 1);
    assert_eq!(run_cli(&["preprocess", &bomb_str]), 1);
    assert_eq!(run_cli(&["layout-json", &v_str]), 0);
    assert_eq!(run_cli(&["layout-json", &b_str]), 1);
    assert_eq!(run_cli(&["layout-json", &bomb_str]), 1);
    assert_eq!(run_cli(&["emit-wit", &v_str]), 0);
    assert_eq!(run_cli(&["emit-wit", &b_str]), 1);
    assert_eq!(run_cli(&["emit-js-glue", &v_str]), 0);
    assert_eq!(
        run_cli(&["emit-js-glue", "--out-dir", &glue_dir, &v_str]),
        0
    );
    assert_eq!(run_cli(&["emit-js-glue", &b_str]), 1);
    assert_eq!(run_cli(&["emit-js-glue", "Cargo.toml"]), 1);
    assert_eq!(run_cli(&["inspect-wasm", &wasm_ok.to_string_lossy()]), 0);
    assert_eq!(run_cli(&["inspect-wasm", &wasm_bad.to_string_lossy()]), 1);

    let bin_status = Command::new(env!("CARGO_BIN_EXE_coblang-wasm"))
        .args(["check", "--free", &v_str])
        .status()?;
    assert!(bin_status.success());
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies every interior byte-truncation boundary across Custom, Type, Import, Function, Memory, and Export sections.
///
/// # Errors
///
/// Returns [`CoblangError`] if the complete baseline sections unexpectedly fail validation.
///
/// # Panics
///
/// Panics if any truncated WebAssembly section payload unexpectedly passes validation.
#[test]
fn wasm_binary_section_truncation_every_byte_boundary() -> Result<()> {
    let custom_payload: &[u8] = b"\x04name";
    let type_payload: &[u8] = &[1, 0x60, 1, 0x7F, 1, 0x7F];
    let import_payload: &[u8] = concat!(
        "\x05",
        "\x01m\x01f\x00\x00",
        "\x01m\x01t\x01\x70\x00\x01",
        "\x01m\x01n\x02\x01\x01\x02",
        "\x01m\x01g\x03\x7f\x00",
        "\x01m\x01e\x04\x00\x00",
    )
    .as_bytes();
    let func_payload: &[u8] = &[1, 0];
    let mem_payload: &[u8] = &[1, 0, 1];
    let export_payload: &[u8] = b"\x01\x01x\x03\x00";

    let mut full = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(&mut full, 0, custom_payload);
    push_section(&mut full, 1, type_payload);
    push_section(&mut full, 2, import_payload);
    push_section(&mut full, 3, func_payload);
    push_section(&mut full, 7, export_payload);
    let _summary = validate_and_profile_wasm_bytes("full_ok.wasm", &full)?;

    for (sec_id, payload) in [
        (0_u8, custom_payload),
        (1_u8, type_payload),
        (2_u8, import_payload),
        (3_u8, func_payload),
        (5_u8, mem_payload),
        (7_u8, export_payload),
    ] {
        for cut in 0..payload.len() {
            let Some(prefix) = payload.get(..cut) else {
                continue;
            };
            let mut buf = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
            if sec_id == 3 {
                push_section(&mut buf, 1, type_payload);
            }
            push_section(&mut buf, sec_id, prefix);
            assert!(
                validate_and_profile_wasm_bytes("trunc.wasm", &buf).is_err(),
                "expected section {sec_id} truncated at {cut} to fail"
            );
        }
    }
    Ok(())
}

/// Verifies world, UDF, and alternate-entry identifier error propagation paths in `wit_gen.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any malformed synthetic HIR unit unexpectedly succeeds in WIT generation.
#[test]
fn wit_generator_remaining_error_propagation_paths() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let ok_sym = interner.intern("OK-PROG")?;
    let bad_sym = interner.intern("---")?;
    let ok_prog = make_empty_hir_program(ok_sym);
    let ok_hir = ResolvedHirModule(HirModule {
        programs: vec![ok_prog.clone()],
        ..HirModule::default()
    });
    assert!(
        generate_wit_for_hir(
            &ok_hir,
            &interner,
            &WitDocumentOptions {
                world_name_override: Some(String::from("---")),
                ..WitDocumentOptions::default()
            },
        )
        .is_err()
    );

    let bad_world_hir = ResolvedHirModule(HirModule {
        programs: vec![make_empty_hir_program(bad_sym)],
        ..HirModule::default()
    });
    assert!(
        generate_wit_for_hir(&bad_world_hir, &interner, &WitDocumentOptions::default()).is_err()
    );

    let bad_udf_hir = ResolvedHirModule(HirModule {
        programs: vec![ok_prog.clone()],
        functions: vec![HirFunction {
            name: bad_sym,
            external_name: bad_sym,
            body: make_empty_hir_program(bad_sym),
        }],
        ..HirModule::default()
    });
    assert!(generate_wit_for_hir(&bad_udf_hir, &interner, &WitDocumentOptions::default()).is_err());

    let mut bad_entry_prog = ok_prog;
    bad_entry_prog
        .entry_statements
        .push(HirStmt::AltEntry(Box::new(HirAltEntrySpec {
            entry_name: bad_sym,
            using_params: Vec::new(),
            span: dummy_span(),
        })));
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_entry_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `USING` parameter and `RETURNING` item error propagation paths in `wit_gen.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any malformed parameter or return item unexpectedly succeeds in WIT generation.
#[test]
fn wit_generator_param_and_return_error_propagation_paths() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let ok_sym = interner.intern("OK-PROG")?;
    let bad_sym = interner.intern("---")?;
    let grp_ty = HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let ok_prog = make_empty_hir_program(ok_sym);

    let mut bad_param_prog = ok_prog.clone();
    bad_param_prog
        .data_items
        .push(make_linkage_item(1, Some(bad_sym), HirType::Pointer));
    bad_param_prog.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_param_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut missing_child_grp = make_linkage_item(1, Some(ok_sym), grp_ty.clone());
    missing_child_grp.children = vec![DataItemId::new(999)];
    let mut bad_grp_param_prog = ok_prog.clone();
    bad_grp_param_prog.data_items.push(missing_child_grp);
    bad_grp_param_prog.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_grp_param_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut missing_ret_prog = ok_prog.clone();
    missing_ret_prog.returning_item = Some(DataItemId::new(999));
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![missing_ret_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut bad_ret_grp_prog = ok_prog;
    bad_ret_grp_prog
        .data_items
        .push(make_linkage_item(1, Some(bad_sym), grp_ty));
    bad_ret_grp_prog.returning_item = Some(DataItemId::new(1));
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_ret_grp_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );
    Ok(())
}

/// Verifies nested group-field error propagation in `wit_gen.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any malformed nested group unexpectedly succeeds in WIT generation.
#[test]
fn wit_nested_group_field_error_propagation() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let ok_sym = interner.intern("OK-GRP")?;
    let bad_sym = interner.intern("---")?;
    let grp_ty = HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    };

    let mut p_bad_field = make_empty_hir_program(ok_sym);
    let mut outer1 = make_linkage_item(1, Some(ok_sym), grp_ty.clone());
    outer1.children = vec![DataItemId::new(2)];
    p_bad_field.data_items.push(outer1);
    p_bad_field
        .data_items
        .push(make_linkage_item(2, Some(bad_sym), HirType::Pointer));
    p_bad_field.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![p_bad_field],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut p_bad_subgrp = make_empty_hir_program(ok_sym);
    let mut outer2 = make_linkage_item(1, Some(ok_sym), grp_ty.clone());
    outer2.children = vec![DataItemId::new(2)];
    let mut inner2 = make_linkage_item(2, Some(ok_sym), grp_ty);
    inner2.children = vec![DataItemId::new(999)];
    p_bad_subgrp.data_items.push(outer2);
    p_bad_subgrp.data_items.push(inner2);
    p_bad_subgrp.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![p_bad_subgrp],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );
    Ok(())
}

/// Verifies native `wasi:cli/run` with explicit adapter and remaining error propagation in `component.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if fixture creation or expected component packaging fails.
///
/// # Panics
///
/// Panics if any expected error path unexpectedly succeeds.
#[test]
fn component_packager_edge_branches() -> Result<()> {
    let dir = make_scratch_dir("component_edges")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let explicit_adapter = dir.join("custom_adapter.wasm");
    fs::write(&explicit_adapter, b"\0asm\x01\x00\x00\x00")?;
    let comp_in = dir.join("comp.wasm");
    fs::write(&comp_in, b"\0asm\x0d\x00\x01\x00")?;
    let wit_file = dir.join("demo.wit");
    fs::write(
        &wit_file,
        b"package coblang:generated@0.1.0;\nworld demo {}\n",
    )?;

    let mut p2_core = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(&mut p2_core, 1, &[1, 0x60, 0, 0]);
    push_section(&mut p2_core, 3, &[1, 0]);
    push_section(&mut p2_core, 7, b"\x01\x12wasi:cli/run@0.2.0\x00\x00");
    let p2_core_path = dir.join("p2_core.wasm");
    fs::write(&p2_core_path, &p2_core)?;

    let noop = ScriptedComponentRunner::new(Vec::new());
    let mut base_spec = ComponentPackageSpec {
        core_wasm_path: p2_core_path,
        output_component_path: dir.join("out.wasm"),
        wit_path: None,
        wit_world: None,
        adapter_flavor: ComponentAdapterFlavor::Command,
        explicit_adapter_path: Some(explicit_adapter),
        explicit_wasm_tools_bin: Some(fake_tool),
        wasm_sysroot_dir: None,
    };
    let _built = package_wasip2_component(&base_spec, &noop)?;

    assert!(
        package_wasip2_component(
            &ComponentPackageSpec {
                core_wasm_path: dir.join("missing_core.wasm"),
                ..base_spec.clone()
            },
            &noop,
        )
        .is_err()
    );
    assert!(
        package_wasip2_component(
            &ComponentPackageSpec {
                core_wasm_path: comp_in,
                output_component_path: dir.join("missing_sub/out.wasm"),
                ..base_spec.clone()
            },
            &noop,
        )
        .is_err()
    );
    assert!(
        package_wasip2_component(
            &ComponentPackageSpec {
                explicit_adapter_path: Some(dir.join("missing_adapter.wasm")),
                ..base_spec.clone()
            },
            &noop,
        )
        .is_err()
    );

    let fail_embed = ScriptedComponentRunner::new(vec![Err(CoblangError::InvalidCli {
        message: String::from("spawn fail embed"),
    })]);
    base_spec.wit_path = Some(wit_file);
    assert!(package_wasip2_component(&base_spec, &fail_embed).is_err());

    let fail_new = ScriptedComponentRunner::new(vec![Err(CoblangError::InvalidCli {
        message: String::from("spawn fail new"),
    })]);
    base_spec.wit_path = None;
    assert!(package_wasip2_component(&base_spec, &fail_new).is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
