//! Modularized integration tests for `coblang_wasm_suite`.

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
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Child test slice `part2`.
mod part2;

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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_binary_malformed_rejection_branches() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
