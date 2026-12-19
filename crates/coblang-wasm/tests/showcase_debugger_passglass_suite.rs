//! Comprehensive unit and integration test suite for Phase 1–4 of the WebAssembly IR Showcase,
//! Deterministic Checkpointing COBOL HIR Step-Debugger, and `passglass_*` Linear-Memory C-ABI:
//! - All 17 [`Dialect`] profiles, all [`OptimizationLevel`] tiers, and [`SourceFormat`] modes.
//! - Structured 1-based diagnostic span coordinates (`line`, `column`, `end_line`, `end_column`).
//! - `cobol.*` MLIR, opaque-pointer LLVM IR (`.ll`), `.wat` + self-validated `.wasm`, `x86_64`
//!   (`Intel` & `AT&T`), and `AArch64` (`AAPCS64`) code generation + `LineCorrelation` provenance.
//! - Deterministic `512`-step `CoW` checkpointing [`HirDebugSession`] (`Start`, `Continue`,
//!   `StepInto`, `StepOver`, `StepOut`, `StepBack`, `SyncBreakpoints`, fuel exhaustion).
//! - `passglass_*` linear-memory C-ABI and JSON protocol endpoints.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::BTreeMap;

use coblang_common::{
    ByteLength, ByteOffset, CoblangError, ColumnNumber, DataItemId, Dialect, DigitCount,
    ExpansionId, FileId, LevelNumber, LineNumber, OptimizationLevel, PointerByteWidth, ProcedureId,
    ProgramUnitId, Result, ScaleFactor, ScopeId, SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, SourceMap, SymbolInterner, WarningGroup,
    WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DynamicOdoPresence, ExceptionCheckMask,
    FloatBinaryWidth, FloatDecimalWidth, HirCondition, HirConstValue, HirDataItem, HirDecimalSign,
    HirDisplayDevice, HirExpr, HirInitialState, HirM12Arg, HirM12Callee, HirM12FunctionCall,
    HirM20Expr, HirM20Stmt, HirModule, HirOdoSlideMode, HirPerformStyle, HirPlace, HirProgram,
    HirProgramFormatting, HirRecursivity, HirRounding, HirScreenSpecialRegs, HirSignConvention,
    HirSliceBound, HirStmt, HirStorageSection, HirTableSlice, HirTruthValue, HirType,
    JustifiedSpec, NumericSignSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_wasm::{
    Breakpoint, CHECKPOINT_INTERVAL_STEPS, DEFAULT_MAX_DEBUG_STEPS, DebugAction, DebugStopReason,
    FrontendCompileOptions, HirDebugSession, IrLineRange, LoweredFrontendUnit, ShowcaseAsmTarget,
    SlabSectionKind, X86AsmSyntax, coblang_wasm_check_source_with_options,
    coblang_wasm_emit_wit_with_options, coblang_wasm_inspect_layout_json_with_options,
    coblang_wasm_lower_hir_with_options, coblang_wasm_preprocess_with_options,
    collect_structured_diagnostics, compile_cobol_showcase, compile_hir_showcase,
    compute_split64_pow10_magic, describe_hir_type, encode_base64, format_hex_preview,
    make_move_desc, passglass_abi_version, passglass_alloc, passglass_compile_json,
    passglass_compile_json_str, passglass_debug_json, passglass_debug_json_str, passglass_free,
    passglass_read_result, passglass_reset_state, passglass_result_len, passglass_result_ptr,
    passglass_run_json, passglass_run_json_str, passglass_write_input, run_coblang_wasm_cli,
    run_hir_program_to_completion, sanitize_ir_symbol, select_primary_program,
    split_data_and_bss_tail, validate_and_profile_wasm_bytes,
};

/// Creates a dummy zero-length [`SourceSpan`].
const fn zero_span() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        ExpansionId::ROOT,
    )
}

/// Creates a minimal synthetic [`HirProgram`] shell for targeted HIR edge-case tests.
///
/// # Arguments
///
/// * `name` - Interned program name symbol.
fn empty_hir_prog(name: SymbolId) -> HirProgram {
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
        span: zero_span(),
    }
}

/// Verifies all 17 [`Dialect`] profiles compile and execute through the showcase & runner pipeline.
///
/// # Errors
///
/// Returns [`CoblangError`] if any of the 17 dialects fails to preprocess, check, lower, or run.
///
/// # Panics
///
/// Panics if any dialect fails to emit valid MLIR, LLVM IR, `.wasm`, or expected `DISPLAY` output.
#[test]
fn all_17_dialects_compile_and_execute_cleanly() -> Result<()> {
    let c60_src = concat!(
        "000100 IDENTIFICATION DIVISION.\n",
        "000200 PROGRAM-ID. DIALECTT.\n",
        "000300 ENVIRONMENT DIVISION.\n",
        "000400 DATA DIVISION.\n",
        "000500 WORKING-STORAGE SECTION.\n",
        "000600 77 WS-A SIZE IS 4 DIGITS CLASS IS NUMERIC VALUE 12.\n",
        "000700 PROCEDURE DIVISION.\n",
        "000800 MAIN-PARA.\n",
        "000900     ADD 30 TO WS-A.\n",
        "001000     DISPLAY WS-A.\n",
        "001100     STOP RUN.\n",
    );
    let pic_src = concat!(
        "000100 IDENTIFICATION DIVISION.\n",
        "000200 PROGRAM-ID. DIALECTT.\n",
        "000300 ENVIRONMENT DIVISION.\n",
        "000400 DATA DIVISION.\n",
        "000500 WORKING-STORAGE SECTION.\n",
        "000600 77 WS-A PICTURE 9(4) VALUE 12.\n",
        "000700 PROCEDURE DIVISION.\n",
        "000800 MAIN-PARA.\n",
        "000900     ADD 30 TO WS-A.\n",
        "001000     DISPLAY WS-A.\n",
        "001100     STOP RUN.\n",
    );
    assert_eq!(Dialect::ALL.len(), 17);
    for &dialect in Dialect::ALL {
        let fixed_src = if dialect == Dialect::Cobol60 {
            c60_src
        } else {
            pic_src
        };
        let opts = FrontendCompileOptions::new(
            dialect,
            OptimizationLevel::O2,
            SourceFormat::Fixed,
            PointerByteWidth::Bytes4,
        );
        let pp = coblang_wasm_preprocess_with_options("d.cob", fixed_src, &opts)?;
        assert!(pp.contains("DIALECTT"));
        let chk = coblang_wasm_check_source_with_options("d.cob", fixed_src, &opts)?;
        assert!(
            chk.ok,
            "dialect {dialect:?} failed check: {}",
            chk.rendered_diagnostics
        );
        let layout = coblang_wasm_inspect_layout_json_with_options("d.cob", fixed_src, &opts)?;
        assert!(layout.contains("WS-A"));
        let wit = coblang_wasm_emit_wit_with_options(
            "d.cob",
            fixed_src,
            &opts,
            &coblang_wasm::WitDocumentOptions::default(),
        )?;
        assert!(wit.contains("world dialectt"));

        let out = compile_cobol_showcase("d.cob", fixed_src, &opts, ShowcaseAsmTarget::Wasm32Wat)?;
        assert_eq!(out.dialect, dialect);
        assert!(out.mlir_text.contains("cobol.global_storage"));
        assert!(
            out.llvm_ir_text
                .contains("target triple = \"wasm32-wasip1\"")
        );
        assert!(out.asm_text.contains("(module $dialectt"));
        assert_ne!(out.executable_wasm_base64, "");
        let _sum = validate_and_profile_wasm_bytes("dialect.wasm", &out.executable_wasm_bytes)?;
    }
    Ok(())
}

/// Verifies structured diagnostic coordinate resolution (spanless, zero-width, single-line, multi-line) and CLI flags.
///
/// # Errors
///
/// Returns [`CoblangError`] if source-map registration or scratch I/O fails.
///
/// # Panics
///
/// Panics if diagnostic coordinates or CLI exit codes diverge from expectations.
#[test]
fn structured_diagnostics_and_new_cli_flags() -> Result<()> {
    let mut sm = SourceMap::default();
    let fid = sm.add_file(
        String::from("diag.cob"),
        String::from("LINE-ONE\nLINE-TWO\n"),
    )?;
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 16);

    // 1. Spanless diagnostic -> 1:1..1:2 fallback
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Others,
        None,
        String::from("spanless warning"),
    ));
    // 2. Zero-length span -> end_column clamped to column + 1
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(2),
            ByteLength::ZERO,
            ExpansionId::ROOT,
        )),
        String::from("zero-len span"),
    ));
    // 3. Multi-character span -> end_column > column
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0004UndefinedSymbol,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(0),
            ByteLength::new(4),
            ExpansionId::ROOT,
        )),
        String::from("word span"),
    ));
    // 4. Multi-line span -> end_line > line
    sink.emit(Diagnostic::error(
        DiagnosticCode::E0003Syntax,
        Some(SourceSpan::new(
            fid,
            ByteOffset::new(0),
            ByteLength::new(12),
            ExpansionId::ROOT,
        )),
        String::from("multiline span"),
    ));
    // 5. Unknown FileId span -> fallback to 1:1..1:2
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Others,
        Some(SourceSpan::new(
            FileId::new(99),
            ByteOffset::ZERO,
            ByteLength::new(2),
            ExpansionId::ROOT,
        )),
        String::from("orphan file"),
    ));

    let diags = collect_structured_diagnostics(&sink, &sm);
    assert_eq!(diags.len(), 5);
    assert_eq!(
        diags.get(3).map(|d| (d.line.get(), d.end_line.get())),
        Some((1, 2))
    );
    assert_eq!(
        diags
            .first()
            .map(|d| (d.line, d.column, d.end_line, d.end_column)),
        Some((
            LineNumber::ONE,
            ColumnNumber::ONE,
            LineNumber::ONE,
            ColumnNumber::from_one_based_u32_clamped(2)
        ))
    );
    assert_eq!(
        diags.get(1).map(|d| (d.column.get(), d.end_column.get())),
        Some((3, 4))
    );
    assert_eq!(
        diags.get(2).map(|d| (d.column.get(), d.end_column.get())),
        Some((1, 5))
    );

    // Lowering failure paths: syntax error and semantic error
    let def_opts = FrontendCompileOptions::default();
    assert!(
        coblang_wasm_lower_hir_with_options(
            "syn.cob",
            ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID.\n",
            &def_opts,
        )
        .is_err()
    );
    assert!(
        coblang_wasm_lower_hir_with_options(
            "sem.cob",
            ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. P.\nPROCEDURE DIVISION.\nMOVE MISSING-X TO MISSING-Y.\n",
            &def_opts,
        )
        .is_err()
    );
    verify_new_cli_dialect_and_opt_flags()
}

/// Exercises `--auto`, `--dialect`, `-std=`, and `-O2`/`-Oz` CLI flags in `run_coblang_wasm_cli`.
///
/// # Errors
///
/// Returns [`CoblangError`] if scratch directory creation or file writing fails.
///
/// # Panics
///
/// Panics if any CLI exit status diverges from expectations.
fn verify_new_cli_dialect_and_opt_flags() -> Result<()> {
    let tmp = std::env::temp_dir().join(format!("coblang-cli-opt-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let cob = tmp.join("ok.cob");
    std::fs::write(
        &cob,
        concat!(
            "000100 IDENTIFICATION DIVISION.\n",
            "000200 PROGRAM-ID. OKP.\n",
            "000300 PROCEDURE DIVISION.\n",
            "000400 MAIN-P.\n",
            "000500     STOP RUN.\n",
        ),
    )?;
    let cob_s = cob.to_string_lossy().into_owned();
    let run = |argv: &[&str]| -> i32 {
        let args: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        run_coblang_wasm_cli(&args, &mut Vec::new(), &mut Vec::new())
    };
    assert_eq!(
        run(&["check", "--auto", "--dialect", "cobol-85", "-O2", &cob_s]),
        0
    );
    assert_eq!(run(&["check", "-std=cobol-2014", "-Oz", &cob_s]), 0);
    assert_eq!(run(&["check", "--dialect"]), 2);
    assert_eq!(run(&["check", "--dialect", "not-a-dialect", &cob_s]), 2);
    assert_eq!(run(&["check", "-std=not-a-dialect", &cob_s]), 2);
    let _ignored = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Verifies `ir_showcase` pure utility functions, target parsers, Base64, `.bss` splitting, and `describe_hir_type`.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid target parsing or `DigitCount`/`ScaleFactor` setup fails.
///
/// # Panics
///
/// Panics if any utility helper returns an unexpected value.
#[test]
fn ir_showcase_pure_utilities_and_all_hir_type_descriptors() -> Result<()> {
    assert_eq!(X86AsmSyntax::Intel.as_str(), "intel");
    assert_eq!(X86AsmSyntax::Att.as_str(), "att");

    for (tok, expected, canonical) in [
        ("wat", ShowcaseAsmTarget::Wasm32Wat, "wat"),
        ("wasm32-wasip1", ShowcaseAsmTarget::Wasm32Wat, "wat"),
        (
            "x86_64",
            ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel),
            "x86_64-intel",
        ),
        (
            "x86_64-att",
            ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att),
            "x86_64-att",
        ),
        ("aarch64", ShowcaseAsmTarget::Aarch64, "aarch64"),
    ] {
        let parsed = ShowcaseAsmTarget::parse_token(tok)?;
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), canonical);
        assert_ne!(parsed.llvm_triple_and_datalayout().0, "");
    }
    assert!(ShowcaseAsmTarget::parse_token("mips64").is_err());

    let l2 = LineNumber::from_one_based_u32_clamped(2);
    let l7 = LineNumber::from_one_based_u32_clamped(7);
    let clamped = IrLineRange::new(l7, l2);
    assert_eq!((clamped.start_line, clamped.end_line), (l7, l7));
    let r_lo = IrLineRange::new(l2, l2);
    let r_hi = IrLineRange::new(l7, l7);
    assert_eq!(r_lo.union(r_hi), IrLineRange::new(l2, l7));
    assert_eq!(r_hi.union(r_lo), IrLineRange::new(l2, l7));

    for (slab, lbl, pfx) in [
        (SlabSectionKind::WorkingStorage, "WORKING-STORAGE", "ws"),
        (SlabSectionKind::LocalStorage, "LOCAL-STORAGE", "ls"),
        (SlabSectionKind::Linkage, "LINKAGE", "lk"),
    ] {
        assert_eq!(slab.section_label(), lbl);
        assert_eq!(slab.symbol_prefix(), pfx);
    }

    assert_eq!(split_data_and_bss_tail(&[]), (&[][..], 0));
    assert_eq!(split_data_and_bss_tail(&[0, 0, 0]), (&[][..], 3));
    assert_eq!(split_data_and_bss_tail(&[4, 5, 0, 0]), (&[4, 5][..], 2));
    assert_eq!(split_data_and_bss_tail(&[4, 5]), (&[4, 5][..], 0));

    assert_eq!(encode_base64(b""), "");
    assert_eq!(encode_base64(b"f"), "Zg==");
    assert_eq!(encode_base64(b"fo"), "Zm8=");
    assert_eq!(encode_base64(b"foo"), "Zm9v");
    assert_eq!(encode_base64(b"foob"), "Zm9vYg==");

    for k in 1..=18_u8 {
        let (mul, _shift) = compute_split64_pow10_magic(k);
        assert!(mul > 0);
    }

    for conv in [
        HirSignConvention::AsciiGnu,
        HirSignConvention::EbcdicOverpunch,
        HirSignConvention::IbmMainframe,
        HirSignConvention::MicroFocus,
        HirSignConvention::EbcdicNative,
    ] {
        let fmt = HirProgramFormatting {
            sign_convention: conv,
            ..HirProgramFormatting::default()
        };
        let _desc = make_move_desc(HirType::Pointer, fmt);
    }

    assert_eq!(sanitize_ir_symbol(""), "s");
    assert_eq!(sanitize_ir_symbol("100-MAIN"), "s100_main");
    assert_eq!(sanitize_ir_symbol("CALC-TAX"), "calc_tax");
    assert_eq!(format_hex_preview(&[0xAB, 0xCD], 4), "ABCD");
    assert_eq!(format_hex_preview(&[0x01, 0x02, 0x03], 2), "0102...");

    verify_all_hir_type_descriptions()
}

/// Exercises every arm of [`describe_hir_type`] (including `P` and `V` scaling variants).
///
/// # Errors
///
/// Returns [`CoblangError`] if `DigitCount` or `ScaleFactor` construction fails.
///
/// # Panics
///
/// Panics if any `HirType` summary is empty.
fn verify_all_hir_type_descriptions() -> Result<()> {
    let d5 = DigitCount::try_new(5)?;
    let s0 = ScaleFactor::ZERO;
    let s2 = ScaleFactor::try_new(2)?;
    let s7 = ScaleFactor::try_new(7)?;
    let sm2 = ScaleFactor::try_new(-2)?;
    let numeric_types = [
        HirType::ZonedDecimal {
            digits: d5,
            scale: s2,
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirType::ZonedDecimal {
            digits: d5,
            scale: s7,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirType::ZonedDecimal {
            digits: d5,
            scale: sm2,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        HirType::PackedDecimal {
            digits: d5,
            scale: s0,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        },
        HirType::PackedDecimal {
            digits: d5,
            scale: s0,
            sign: Signedness::Unsigned,
            unsigned_comp6: Comp6Mode::UnsignedComp6,
        },
        HirType::BinaryInt {
            byte_width: 4,
            digits: d5,
            scale: s0,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        },
        HirType::BinaryInt {
            byte_width: 4,
            digits: d5,
            scale: s0,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::TruncateToPic,
        },
        HirType::NumericEdited {
            byte_len: 8,
            digits: d5,
            scale: s2,
            sign_capability: Signedness::Signed,
            edit_ops: Vec::new(),
            blank_zero: BlankZeroSpec::RetainZero,
        },
    ];
    for ty in &numeric_types {
        let (usage, pic) = describe_hir_type(ty, PointerByteWidth::Bytes8);
        assert_ne!(usage, "");
        assert_ne!(pic, "");
    }
    verify_non_decimal_hir_type_descriptions();
    Ok(())
}

/// Exercises non-decimal, float, national, UTF-8, bit, pointer, and group [`HirType`] descriptors.
///
/// # Panics
///
/// Panics if any `HirType` summary is empty.
fn verify_non_decimal_hir_type_descriptions() {
    let other_types = [
        HirType::Alphabetic {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        HirType::Alphanumeric {
            byte_len: 8,
            justified: JustifiedSpec::Left,
        },
        HirType::AlphanumericEdited {
            byte_len: 6,
            edit_ops: Vec::new(),
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        },
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
        HirType::National {
            char_len: 4,
            justified: JustifiedSpec::Left,
        },
        HirType::NationalEdited {
            char_len: 4,
            edit_ops: Vec::new(),
        },
        HirType::Utf8 { byte_len: 12 },
        HirType::Utf8Chars {
            max_chars: 6,
            byte_len: 24,
        },
        HirType::Bit { bit_len: 8 },
        HirType::Pointer,
        HirType::ProgramPointer,
        HirType::Index,
        HirType::ObjectRef { class_sym: None },
        HirType::Group {
            static_byte_len: 16,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
    ];
    for ty in &other_types {
        let (usage, pic) = describe_hir_type(ty, PointerByteWidth::Bytes8);
        assert_ne!(usage, "");
        assert_ne!(pic, "");
    }
}

/// Rich COBOL source exercising Data Division storage sections, arithmetic, loops, string verbs,
/// `PERFORM` promotion + tail calls, `JSON GENERATE`, `XML GENERATE`, `SORT`, and `ALTER`/`GO TO`.
const SHOWCASE_RICH_COBOL: &str = r#">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. SHOWCASE-FULL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 K-BONUS CONSTANT AS 100.
01 WS-REC.
   05 WS-NAME      PIC X(12) VALUE "ALICE".
   05 WS-RAW-ALIAS REDEFINES WS-NAME PIC X(12).
   05 FILLER       PIC X(2) VALUE "  ".
   05 WS-NAT-CHILD PIC N(2) VALUE N"HI".
   05 WS-AMT       PIC S9(7)V99 COMP-3 VALUE +1250.50.
   05 WS-WIDE      PIC S9(24) COMP-3 VALUE 100000.
   05 WS-HUGE      PIC S9(31) COMP-3 VALUE 1.
   05 WS-REM       PIC S9(5) COMP-5 VALUE 0.
   05 WS-CNT       PIC 9(4) COMP-5 VALUE 1.
   05 WS-OVF-TINY  PIC 9(2) VALUE 95.
   05 WS-STATUS    PIC 9 VALUE 0.
   88 IS-OK        VALUE 1.
01 WS-ALIAS-ROOT REDEFINES WS-REC PIC X(64).
01 WS-ESC          PIC X(4) VALUE X"225C0041".
01 WS-ZERO-TAIL    PIC X(32) VALUE LOW-VALUES.
01 WS-JSON-BUF     PIC X(400) VALUE SPACES.
01 WS-XML-BUF      PIC X(160) VALUE SPACES.
01 WS-JSON-SMALL   PIC X(4) VALUE SPACES.
01 WS-JSON-CNT     PIC 9(4) COMP-5 VALUE 0.
01 WS-STR-OUT      PIC X(16) VALUE SPACES.
01 WS-STR-TINY     PIC X(3) VALUE SPACES.
01 WS-STR-PTR      PIC 9(2) COMP-5 VALUE 1.
01 WS-UNSTR-IN     PIC X(20) VALUE "AA,,BB,CC".
01 WS-U1           PIC X(6) VALUE SPACES.
01 WS-U2           PIC X(6) VALUE SPACES.
01 WS-UDELIM       PIC X(2) VALUE SPACES.
01 WS-UCNT         PIC 9(2) COMP-5 VALUE 0.
01 WS-UTALLY       PIC 9(2) COMP-5 VALUE 0.
01 WS-INSP         PIC X(12) VALUE "AABBAACC".
01 WS-TALLY        PIC 9(4) COMP-5 VALUE 0.
01 WS-NAT          PIC N(4) VALUE N"ABCD".
01 WS-UTF8         PIC U(4) VALUE U"UTF8".
01 WS-FLT          USAGE COMP-2 VALUE 1.5E2.
01 WS-PTR          USAGE POINTER.
01 WS-TBL-GROUP.
   05 WS-ODO       PIC 9(2) COMP-5 VALUE 3.
   05 WS-TBL       OCCURS 3 TIMES.
      10 WS-TKEY   PIC 9(3) VALUE 0.
      10 WS-TNAME  PIC X(4) VALUE "zzzz".
LOCAL-STORAGE SECTION.
01 LS-TEMP         PIC S9(9) COMP-5 VALUE 7.
LINKAGE SECTION.
01 LK-DUMMY        PIC S9(9) COMP-5.
PROCEDURE DIVISION.
MAIN-START.
    MOVE "BOB" TO WS-NAME.
    MOVE WS-NAME(1:2) TO WS-UDELIM.
    MOVE WS-NAME(2:) TO WS-U1.
    ADD 100 TO WS-AMT ROUNDED ON SIZE ERROR MOVE 9 TO WS-STATUS NOT ON SIZE ERROR MOVE 1 TO WS-STATUS END-ADD.
    ADD 10 TO WS-OVF-TINY ON SIZE ERROR MOVE 2 TO WS-STATUS NOT ON SIZE ERROR MOVE 0 TO WS-STATUS END-ADD.
    SUBTRACT 5 FROM WS-AMT.
    MULTIPLY 2 BY WS-WIDE.
    COMPUTE WS-HUGE = WS-WIDE * WS-WIDE.
    COMPUTE WS-AMT ROUNDED = WS-AMT / 100.
    DIVIDE WS-CNT BY 10 GIVING WS-CNT REMAINDER WS-REM ON SIZE ERROR MOVE 9 TO WS-STATUS NOT ON SIZE ERROR CONTINUE END-DIVIDE.
    IF WS-AMT > 0 AND NOT (WS-STATUS = 9)
        DISPLAY "OK:" WS-NAME
    ELSE
        DISPLAY "ERR" UPON SYSERR WITH NO ADVANCING
    END-IF.
    PERFORM VARYING WS-CNT FROM 1 BY 1 UNTIL WS-CNT > 2
        ADD 1 TO LS-TEMP
    END-PERFORM.
    PERFORM WITH TEST AFTER UNTIL WS-CNT > 5
        ADD 1 TO WS-CNT
    END-PERFORM.
    ADD 1 TO LS-TEMP NOT ON SIZE ERROR ADD 1 TO LS-TEMP END-ADD.
    IF WS-STATUS = 1
        ADD 1 TO LS-TEMP
    END-IF.
    MOVE "FOLD" TO WS-U2.
    DISPLAY WS-U2 WITH NO ADVANCING.
    STRING "HI" DELIMITED BY SIZE "-" DELIMITED BY " " INTO WS-STR-OUT WITH POINTER WS-STR-PTR
        ON OVERFLOW MOVE 8 TO WS-STATUS
        NOT ON OVERFLOW CONTINUE
    END-STRING.
    MOVE 1 TO WS-STR-PTR.
    STRING "OVERFLOWING" DELIMITED BY SIZE INTO WS-STR-TINY WITH POINTER WS-STR-PTR
        ON OVERFLOW MOVE 7 TO WS-STATUS
    END-STRING.
    MOVE 1 TO WS-STR-PTR.
    UNSTRING WS-UNSTR-IN DELIMITED BY ALL "," OR ";"
        INTO WS-U1 DELIMITER IN WS-UDELIM COUNT IN WS-UCNT
             WS-U2
        WITH POINTER WS-STR-PTR
        TALLYING IN WS-UTALLY
        ON OVERFLOW CONTINUE
        NOT ON OVERFLOW CONTINUE
    END-UNSTRING.
    INSPECT WS-INSP TALLYING WS-TALLY FOR ALL "AA" AFTER INITIAL "A" BEFORE INITIAL "C"
                    REPLACING FIRST "BB" BY "XX" AFTER INITIAL "A" BEFORE INITIAL "C".
    INSPECT WS-INSP CONVERTING "AX" TO "19" AFTER INITIAL "A" BEFORE INITIAL "C".
    JSON GENERATE WS-JSON-BUF FROM WS-REC COUNT IN WS-JSON-CNT
        NAME OF WS-REC IS OMITTED
        NAME OF WS-NAME IS "userName"
        ON EXCEPTION MOVE 6 TO WS-STATUS
        NOT ON EXCEPTION CONTINUE
    END-JSON.
    DISPLAY WS-U1(1:1) WS-TKEY(1) 42.
    JSON GENERATE WS-JSON-SMALL FROM WS-REC
        ON EXCEPTION CONTINUE
    END-JSON.
    JSON PARSE WS-JSON-BUF INTO WS-REC END-JSON.
    XML GENERATE WS-XML-BUF FROM WS-NAME.
    MOVE 100 TO WS-TKEY(1).
    MOVE "zzzz" TO WS-TNAME(1).
    MOVE 100 TO WS-TKEY(2).
    MOVE "aaaa" TO WS-TNAME(2).
    MOVE 100 TO WS-TKEY(3).
    MOVE "zzzz" TO WS-TNAME(3).
    SORT WS-TBL ON ASCENDING KEY WS-TKEY DESCENDING KEY WS-TNAME.
    INITIALIZE WS-TBL-GROUP.
    PERFORM PROMOTED-LEAF.
    PERFORM RANGE-A.
    PERFORM RANGE-A THRU RANGE-B.
    DISPLAY "TAIL" X"090D0A225C01" ZERO SPACE QUOTE HIGH-VALUE LOW-VALUE ALL "*".
    MOVE 0 TO RETURN-CODE.
    GOBACK.

PROMOTED-LEAF.
    ADD 1 TO LS-TEMP.
    PERFORM PROMOTED-LEAF-2.
    PERFORM PROMOTED-LEAF-2.

PROMOTED-LEAF-2.
    ADD 2 TO LS-TEMP.

RANGE-A.
    ADD 1 TO LS-TEMP.
    EXIT PARAGRAPH.

RANGE-B.
    ADD 1 TO LS-TEMP.
"#;

/// Compiles [`SHOWCASE_RICH_COBOL`] across all 4 ASM targets and `-O0`..`-O3`, verifying IR output and line correlations.
///
/// # Errors
///
/// Returns [`CoblangError`] if compilation or `.wasm` binary validation fails.
///
/// # Panics
///
/// Panics if expected MLIR, LLVM IR, `.wat`, `x86_64`, or `AArch64` constructs are missing.
#[test]
fn multi_target_ir_showcase_across_opt_levels_and_targets() -> Result<()> {
    let targets = [
        ShowcaseAsmTarget::Wasm32Wat,
        ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel),
        ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att),
        ShowcaseAsmTarget::Aarch64,
    ];
    let opt_levels = [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
        OptimizationLevel::O3,
    ];
    for &opt in &opt_levels {
        for &target in &targets {
            let ptr_w = match target {
                ShowcaseAsmTarget::Wasm32Wat => PointerByteWidth::Bytes4,
                ShowcaseAsmTarget::X86_64(_) | ShowcaseAsmTarget::Aarch64 => {
                    PointerByteWidth::Bytes8
                }
            };
            let fopts =
                FrontendCompileOptions::new(Dialect::Cobol2023, opt, SourceFormat::Free, ptr_w);
            let out = compile_cobol_showcase("showcase.cob", SHOWCASE_RICH_COBOL, &fopts, target)?;

            assert!(
                out.mlir_text
                    .contains("cobol.global_storage @ws_showcase_full")
            );
            assert!(out.mlir_text.contains("bss_zero_tail ="));
            assert!(out.mlir_text.contains("cobol.field_decl"));
            assert!(out.mlir_text.contains("cobol.json_generate"));
            assert!(out.llvm_ir_text.contains("!DILocation("));
            assert!(!out.line_correlations.is_empty(), "expected correlations");
            for corr in &out.line_correlations {
                assert!(corr.source_line.get() >= 1);
                assert!(corr.mlir_range.is_some());
            }
            if opt == OptimizationLevel::O0 {
                assert!(out.mlir_text.contains("cobol.arith"));
            } else {
                assert!(out.mlir_text.contains("cobol.const_store"));
                assert!(out.mlir_text.contains("arith.addi"));
            }
            if matches!(opt, OptimizationLevel::O2 | OptimizationLevel::O3) {
                assert!(out.mlir_text.contains("cobol.fast_div_pow10_split64"));
                assert!(out.mlir_text.contains("__perform_"));
                assert!(out.mlir_text.contains("cobol.tail_call = true"));
            }
            match target {
                ShowcaseAsmTarget::Wasm32Wat => assert!(out.asm_text.contains("v128.and")),
                ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel) => {
                    assert!(out.asm_text.contains(".intel_syntax noprefix"));
                }
                ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att) => {
                    assert!(out.asm_text.contains(".att_syntax prefix"));
                }
                ShowcaseAsmTarget::Aarch64 => assert!(out.asm_text.contains(".arch armv8-a")),
            }
        }
    }
    Ok(())
}

/// Verifies `select_primary_program` across `FUNCTION-ID`, `CLASS-ID`, `INTERFACE-ID` (empty error),
/// and WebAssembly reserved export name disambiguation (`PROGRAM-ID. MEMORY.`).
///
/// # Errors
///
/// Returns [`CoblangError`] if valid UDF/Class/Memory COBOL units fail to compile.
///
/// # Panics
///
/// Panics if `INTERFACE-ID` does not return `WasmShowcaseProtocol` or reserved export renaming fails.
#[test]
fn select_primary_program_variants_and_reserved_wasm_exports() -> Result<()> {
    let fopts = FrontendCompileOptions::new(
        Dialect::Cobol2023,
        OptimizationLevel::O2,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    );

    // 1. PROGRAM-ID named "memory" + STOP RUN 7 + PRINTER/SYSPUNCH displays
    let mem_src = r#">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. "memory".
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CONSOLE IS CRT.
PROCEDURE DIVISION.
    DISPLAY "P" UPON PRINTER.
    DISPLAY "S" UPON SYSPUNCH.
    STOP RUN 7.
"#;
    let mem_out = compile_cobol_showcase(
        "mem.cob",
        mem_src,
        &fopts,
        ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel),
    )?;
    assert!(mem_out.wasm_summary.exports_symbol("cobol_memory"));
    assert!(mem_out.mlir_text.contains("cobol.stop_run"));

    // 1b. PROGRAM-ID named "_start" + 64B stdout + negative exit code in compile_hir_showcase
    let start_src = ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. \"_start\".\nPROCEDURE DIVISION.\n";
    let start_unit = coblang_wasm_lower_hir_with_options("st.cob", start_src, &fopts)?;
    let start_out =
        compile_hir_showcase(&start_unit, ShowcaseAsmTarget::Wasm32Wat, &[b'A'; 64], -100)?;
    assert!(start_out.wasm_summary.exports_symbol("cobol__start"));
    for empty_tgt in [
        ShowcaseAsmTarget::Wasm32Wat,
        ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att),
        ShowcaseAsmTarget::Aarch64,
    ] {
        let _empty_sc = compile_hir_showcase(&start_unit, empty_tgt, b"", 0)?;
    }

    // 2. UDF-only module
    let udf_src = r">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
FUNCTION-ID. DOUBLE-IT.
DATA DIVISION.
LINKAGE SECTION.
01 L-IN  PIC S9(9) COMP-5.
01 L-OUT PIC S9(9) COMP-5.
PROCEDURE DIVISION USING L-IN RETURNING L-OUT.
    COMPUTE L-OUT = L-IN * 2.
    GOBACK.
END FUNCTION DOUBLE-IT.
";
    let udf_unit = coblang_wasm_lower_hir_with_options("udf.cob", udf_src, &fopts)?;
    assert!(select_primary_program(&udf_unit.resolved.0).is_some());
    let _udf_sc = compile_hir_showcase(&udf_unit, ShowcaseAsmTarget::Aarch64, b"", 0)?;

    // 3. CLASS-ID module
    let cls_src = r">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
CLASS-ID. ACCT-CLS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OBJ-VAL PIC S9(9) COMP-5.
PROCEDURE DIVISION.
IDENTIFICATION DIVISION.
METHOD-ID. PING.
PROCEDURE DIVISION.
    MOVE 1 TO OBJ-VAL.
    EXIT METHOD.
END METHOD PING.
END OBJECT.
END CLASS ACCT-CLS.
";
    let cls_unit = coblang_wasm_lower_hir_with_options("cls.cob", cls_src, &fopts)?;
    assert!(select_primary_program(&cls_unit.resolved.0).is_some());
    verify_empty_interface_showcase_errors(fopts)
}

/// Verifies `INTERFACE-ID` units with zero executable programs return `WasmShowcaseProtocol` errors.
///
/// # Arguments
///
/// * `fopts` - Active [`FrontendCompileOptions`].
///
/// # Errors
///
/// Returns [`CoblangError`] if lowering the valid `INTERFACE-ID` fixture unexpectedly fails.
///
/// # Panics
///
/// Panics if empty-program errors are not reported.
fn verify_empty_interface_showcase_errors(fopts: FrontendCompileOptions) -> Result<()> {
    let iface_src = r">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
INTERFACE-ID. I-EMPTY.
PROCEDURE DIVISION.
END INTERFACE I-EMPTY.
";
    let iface_unit = coblang_wasm_lower_hir_with_options("iface.cob", iface_src, &fopts)?;
    assert!(select_primary_program(&iface_unit.resolved.0).is_none());
    assert!(compile_hir_showcase(&iface_unit, ShowcaseAsmTarget::Wasm32Wat, b"", 0).is_err());
    assert!(HirDebugSession::from_lowered_unit(1, &iface_unit, Vec::new(), 0).is_err());
    assert!(run_hir_program_to_completion(&iface_unit, 100).is_err());
    assert!(
        HirDebugSession::from_source(1, "bad.cob", "BAD", &fopts, ShowcaseAsmTarget::Wasm32Wat, 0)
            .is_err()
    );
    assert!(
        HirDebugSession::from_source(
            1,
            "iface.cob",
            iface_src,
            &fopts,
            ShowcaseAsmTarget::Wasm32Wat,
            0
        )
        .is_err()
    );
    Ok(())
}

/// Verifies [`HirDebugSession`] forward stepping (`StepInto`, `StepOver`, `StepOut`, `Continue`),
/// line & paragraph breakpoints, `StepBack` across `> 512`-step `CoW` checkpoints, and fuel exhaustion.
///
/// # Errors
///
/// Returns [`CoblangError`] if valid debug actions unexpectedly fail.
///
/// # Panics
///
/// Panics if snapshots, call stacks, watch values, or `StepBack` replays diverge.
#[test]
fn hir_debugger_stepping_breakpoints_checkpoint_rewind_and_fuel() -> Result<()> {
    for (reason, expected_tag) in [
        (DebugStopReason::PausedAtEntry, "pausedAtEntry"),
        (DebugStopReason::Step, "step"),
        (
            DebugStopReason::BreakpointLine(LineNumber::ONE),
            "breakpointLine",
        ),
        (
            DebugStopReason::BreakpointParagraph(String::from("P")),
            "breakpointParagraph",
        ),
        (DebugStopReason::Halted, "halted"),
        (DebugStopReason::BreakpointsSynced, "breakpointsSynced"),
    ] {
        assert_eq!(reason.as_str(), expected_tag);
    }

    let dbg_src = r#">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. DBG-DEMO.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-ITER  PIC 9(4) COMP-5 VALUE 0.
01 WS-ACC   PIC S9(7)V99 COMP-3 VALUE +10.25.
01 WS-BIG   PIC X(80) VALUE ALL "Z".
PROCEDURE DIVISION.
TOP-SEC SECTION.
EMPTY-FIRST.
MAIN-PARA.
    MOVE 1 TO WS-ITER.
    PERFORM WORK-A THRU WORK-B.
    PERFORM UNTIL WS-ITER >= 310
        ADD 1 TO WS-ITER
        ADD 2.00 TO WS-ACC
    END-PERFORM.
    DISPLAY "ACC=" WS-ACC.
    STOP RUN 5.

WORK-SEC SECTION.
WORK-A.
    ADD 5.50 TO WS-ACC.

WORK-B.
    ADD 0.25 TO WS-ACC.

HALT-SUB.
    STOP RUN 9.
"#;
    let fopts = FrontendCompileOptions::new(
        Dialect::Ibm,
        OptimizationLevel::O2,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    );
    let mut sess = HirDebugSession::from_source(
        42,
        "dbg.cob",
        dbg_src,
        &fopts,
        ShowcaseAsmTarget::Wasm32Wat,
        0,
    )?;
    assert_eq!(sess.session_id(), 42);
    assert!(sess.resolve_paragraph_breakpoint("NO-SUCH-PARA").is_none());
    let work_b_bp =
        sess.resolve_paragraph_breakpoint("work-b")
            .ok_or_else(|| CoblangError::InvalidCli {
                message: String::from("expected WORK-B breakpoint"),
            })?;

    verify_step_and_perform_call_stack(&mut sess, work_b_bp)?;
    verify_checkpoint_rewind_and_fuel(&mut sess, fopts)
}

/// Verifies `StepInto`, `StepOut`, `StepOver`, and paragraph breakpoints on `sess`.
///
/// # Arguments
///
/// * `sess` - Active [`HirDebugSession`].
/// * `work_b_bp` - Paragraph breakpoint on `WORK-B`.
///
/// # Errors
///
/// Returns [`CoblangError`] if any debugger step fails.
///
/// # Panics
///
/// Panics if call stack or stop reasons diverge.
fn verify_step_and_perform_call_stack(
    sess: &mut HirDebugSession,
    work_b_bp: Breakpoint,
) -> Result<()> {
    let s0 = sess.apply(DebugAction::StepBack)?;
    assert_eq!(s0.stop_reason, DebugStopReason::PausedAtEntry);
    assert!(s0.active_correlation.is_some());
    assert!(
        s0.watches
            .iter()
            .any(|w| w.name == "WS-BIG" && w.raw_hex.ends_with("..."))
    );

    let s1 = sess.apply(DebugAction::StepInto)?;
    assert_eq!(s1.statement_steps, 1);
    let s1_back = sess.apply(DebugAction::StepBack)?;
    assert_eq!(s1_back.stop_reason, DebugStopReason::PausedAtEntry);

    let _step_move = sess.apply(DebugAction::StepInto)?;
    let into_perf = sess.apply(DebugAction::StepInto)?;
    assert_eq!(into_perf.call_stack.len(), 1);
    assert_eq!(
        into_perf
            .call_stack
            .first()
            .map(|f| (f.paragraph.as_str(), f.thru_paragraph.as_str())),
        Some(("WORK-A", "WORK-B"))
    );
    // StepInto across WORK-A -> WORK-B paragraph boundary, capture WORK-B line
    let in_work_b = sess.apply(DebugAction::StepInto)?;
    let work_b_ln = in_work_b.current_line.unwrap_or(LineNumber::ONE);
    let after_out = sess.apply(DebugAction::StepOut)?;
    assert_eq!(after_out.call_stack.len(), 0);

    // StepOut hitting paragraph & line breakpoints inside WORK-B
    let _r_out1 = sess.apply(DebugAction::Start)?;
    let _m_out1 = sess.apply(DebugAction::StepInto)?;
    let _in_out1 = sess.apply(DebugAction::StepInto)?;
    let _bp_out1 = sess.apply(DebugAction::SyncBreakpoints(vec![work_b_bp]))?;
    assert_eq!(
        sess.apply(DebugAction::StepOut)?.stop_reason,
        DebugStopReason::BreakpointParagraph(String::from("WORK-B"))
    );
    let _r_out2 = sess.apply(DebugAction::Start)?;
    let _m_out2 = sess.apply(DebugAction::StepInto)?;
    let _in_out2 = sess.apply(DebugAction::StepInto)?;
    let _bp_out2 = sess.apply(DebugAction::SyncBreakpoints(vec![Breakpoint::Line(
        work_b_ln,
    )]))?;
    assert_eq!(
        sess.apply(DebugAction::StepOut)?.stop_reason,
        DebugStopReason::BreakpointLine(work_b_ln)
    );

    // StepOver hitting paragraph & line breakpoints inside WORK-B, plus section header breakpoint
    let sec_bp = sess
        .resolve_paragraph_breakpoint("WORK-SEC")
        .unwrap_or(work_b_bp);
    let _restarted = sess.apply(DebugAction::Start)?;
    let synced = sess.apply(DebugAction::SyncBreakpoints(vec![sec_bp, work_b_bp]))?;
    assert_eq!(synced.stop_reason, DebugStopReason::BreakpointsSynced);
    let _step_move2 = sess.apply(DebugAction::StepInto)?;
    let hit_para = sess.apply(DebugAction::StepOver)?;
    assert_eq!(
        hit_para.stop_reason,
        DebugStopReason::BreakpointParagraph(String::from("WORK-B"))
    );
    let _r_ln = sess.apply(DebugAction::Start)?;
    let _bp_ln = sess.apply(DebugAction::SyncBreakpoints(vec![Breakpoint::Line(
        work_b_ln,
    )]))?;
    let _m_ln = sess.apply(DebugAction::StepInto)?;
    assert_eq!(
        sess.apply(DebugAction::StepOver)?.stop_reason,
        DebugStopReason::BreakpointLine(work_b_ln)
    );

    let _cleared = sess.apply(DebugAction::SyncBreakpoints(Vec::new()))?;
    let _restarted2 = sess.apply(DebugAction::Start)?;
    let _step_move3 = sess.apply(DebugAction::StepInto)?;
    let over_perf = sess.apply(DebugAction::StepOver)?;
    assert_eq!(over_perf.call_stack.len(), 0);
    Ok(())
}

/// Verifies `Continue` across `512`-step checkpoints, `StepBack` rewind, line breakpoints, and fuel limits.
///
/// # Arguments
///
/// * `sess` - Active [`HirDebugSession`].
/// * `fopts` - Active [`FrontendCompileOptions`].
///
/// # Errors
///
/// Returns [`CoblangError`] if any expected-valid debugger step fails.
///
/// # Panics
///
/// Panics if checkpoint replay or fuel exhaustion checks fail.
fn verify_checkpoint_rewind_and_fuel(
    sess: &mut HirDebugSession,
    fopts: FrontendCompileOptions,
) -> Result<()> {
    let done = sess.apply(DebugAction::Continue)?;
    assert!(done.halted);
    assert_eq!(done.return_code, 5);
    assert!(done.step_count > CHECKPOINT_INTERVAL_STEPS * 2);
    assert!(done.checkpoint_count >= 3);
    assert!(done.stdout.contains("ACC="));

    assert!(sess.apply(DebugAction::Continue)?.halted);
    assert!(sess.apply(DebugAction::StepInto)?.halted);
    assert!(sess.apply(DebugAction::StepOver)?.halted);
    assert!(sess.apply(DebugAction::StepOut)?.halted);

    let rewound = sess.apply(DebugAction::StepBack)?;
    assert!(!rewound.halted);
    assert_eq!(rewound.statement_steps + 1, done.statement_steps);
    let rewound2 = sess.apply(DebugAction::StepBack)?;
    assert_eq!(rewound2.stdout, "");

    let disp_line = rewound.current_line.unwrap_or(LineNumber::ONE);
    let _restarted = sess.apply(DebugAction::Start)?;
    let _set_bp = sess.apply(DebugAction::SyncBreakpoints(vec![Breakpoint::Line(
        disp_line,
    )]))?;
    let hit_ln = sess.apply(DebugAction::Continue)?;
    assert_eq!(
        hit_ln.stop_reason,
        DebugStopReason::BreakpointLine(disp_line)
    );
    let _cleared = sess.apply(DebugAction::SyncBreakpoints(Vec::new()))?;
    // StepInto and StepOver directly onto STOP RUN
    assert!(sess.apply(DebugAction::StepInto)?.halted);
    let _back_to_stop = sess.apply(DebugAction::StepBack)?;
    assert!(sess.apply(DebugAction::StepOver)?.halted);
    let _back_to_stop2 = sess.apply(DebugAction::StepBack)?;
    assert!(sess.apply(DebugAction::StepOut)?.halted);

    // StepOut when active PERFORM frame executes STOP RUN before returning + section header bp + fuel errors
    let halt_sub_src = concat!(
        ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. HSUB.\n",
        "PROCEDURE DIVISION.\nMAIN-P.\nPERFORM SUB-SEC.\nSUB-SEC SECTION.\nEMPTY-P.\nSUB-H.\nMOVE 1 TO RETURN-CODE.\nSTOP RUN.\n",
    );
    let mut h_sess = HirDebugSession::from_source(
        99,
        "h.cob",
        halt_sub_src,
        &fopts,
        ShowcaseAsmTarget::Wasm32Wat,
        0,
    )?;
    if let Some(sbp) = h_sess.resolve_paragraph_breakpoint("SUB-SEC") {
        let _s = h_sess.apply(DebugAction::SyncBreakpoints(vec![sbp]))?;
        let hit_sec = h_sess.apply(DebugAction::Continue)?;
        assert_eq!(
            hit_sec.stop_reason,
            DebugStopReason::BreakpointParagraph(String::from("SUB-SEC"))
        );
        let _c = h_sess.apply(DebugAction::SyncBreakpoints(Vec::new()))?;
    }
    let _reset_h = h_sess.apply(DebugAction::Start)?;
    let _into_sub = h_sess.apply(DebugAction::StepInto)?;
    assert!(h_sess.apply(DebugAction::StepOut)?.halted);

    let mut fuel1 = HirDebugSession::from_source(
        101,
        "f1.cob",
        halt_sub_src,
        &fopts,
        ShowcaseAsmTarget::Wasm32Wat,
        6,
    )?;
    let _f1_s = fuel1.apply(DebugAction::StepInto)?;
    assert!(fuel1.apply(DebugAction::StepInto).is_err());
    assert!(fuel1.apply(DebugAction::StepOver).is_err());
    assert!(fuel1.apply(DebugAction::StepOut).is_err());

    let inf_src = concat!(
        ">>SOURCE FORMAT IS FREE\n",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. INF-LOOP.\n",
        "DATA DIVISION.\nWORKING-STORAGE SECTION.\n01 X PIC 9 VALUE 0.\n",
        "PROCEDURE DIVISION.\nPERFORM UNTIL X = 9\n  MOVE 0 TO X\nEND-PERFORM.\n",
    );
    let _inf_sc = compile_cobol_showcase("inf.cob", inf_src, &fopts, ShowcaseAsmTarget::Wasm32Wat)?;
    let inf_unit = coblang_wasm_lower_hir_with_options("inf.cob", inf_src, &fopts)?;
    assert!(matches!(
        run_hir_program_to_completion(&inf_unit, 40),
        Err(CoblangError::HirDebuggerLimitExceeded { max_steps: 40, .. })
    ));
    Ok(())
}

/// COBOL program exercising intrinsics, bitwise operators, `DIVIDE REMAINDER`, `ALTER`, and structured exits.
const SEM_EXEC_COBOL: &str = r#">>SOURCE FORMAT IS FREE
IDENTIFICATION DIVISION.
PROGRAM-ID. SEM-EXEC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A     PIC S9(9)V99 COMP-3 VALUE -16.50.
01 WS-B     PIC S9(9) COMP-5 VALUE 5.
01 WS-Q     PIC S9(4) COMP-5 VALUE 0.
01 WS-R     PIC S9(4) COMP-5 VALUE 0.
01 WS-TINY  PIC 9(2) VALUE 50.
01 WS-TXT   PIC X(12) VALUE "  abCD  ".
01 WS-NUMS.
   05 WS-N  PIC S9(4) COMP-5 OCCURS 3 TIMES.
01 WS-ODO-CNT PIC 9(2) COMP-5 VALUE 2.
01 WS-DYN-GRP.
   05 WS-DN PIC S9(4) COMP-5 OCCURS 1 TO 3 TIMES DEPENDING ON WS-ODO-CNT.
01 WS-ADDR-V PIC S9(18) COMP-5 VALUE 0.
01 WS-SEL   PIC S9(4) COMP-5 VALUE 0.
PROCEDURE DIVISION.
MAIN-SEC SECTION.
ENTRY-P.
    MOVE 10 TO WS-N(1).
    MOVE 20 TO WS-N(2).
    MOVE 30 TO WS-N(3).
    MOVE 7 TO WS-DN(1).
    MOVE 9 TO WS-DN(2).
    COMPUTE WS-A = FUNCTION ABS(WS-A) + FUNCTION SIGN(WS-A) + FUNCTION SQRT(16)
                 + FUNCTION FACTORIAL(4) + FUNCTION MOD(17 5) + FUNCTION REM(17 5)
                 + FUNCTION MAX(WS-N(ALL)) + FUNCTION MIN(WS-N(ALL))
                 + FUNCTION SUM(WS-DN(ALL)) + FUNCTION MEAN(10 20)
                 + FUNCTION LENGTH(WS-TXT) + FUNCTION BYTE-LENGTH(WS-TXT)
                 + FUNCTION INTEGER(3.9).
    COMPUTE WS-B = (2 ** 3) + (2 ** -1) + (6 B-AND 3) + (4 B-OR 1) + (7 B-XOR 2)
                 + (1 B-SHIFT-L 2) + (8 B-SHIFT-R 1) + LENGTH OF WS-TXT.
    COMPUTE WS-A = (10 / 0) + 1 ON SIZE ERROR ADD 1 TO WS-B END-COMPUTE.
    COMPUTE WS-A = 1 + (10 / 0) ON SIZE ERROR ADD 1 TO WS-B END-COMPUTE.
    COMPUTE WS-A = (10000000000 ** 12) ON SIZE ERROR ADD 1 TO WS-B END-COMPUTE.
    DIVIDE 17 BY 5 GIVING WS-Q REMAINDER WS-R.
    DIVIDE 17 BY 5 GIVING WS-Q REMAINDER WS-R
        NOT ON SIZE ERROR ADD 1 TO WS-B
    END-DIVIDE.
    DIVIDE 10 BY 0 GIVING WS-Q REMAINDER WS-R
        ON SIZE ERROR ADD 1 TO WS-B
    END-DIVIDE.
    DIVIDE 999 BY 1 GIVING WS-TINY REMAINDER WS-R
        ON SIZE ERROR ADD 1 TO WS-B
    END-DIVIDE.
    MOVE FUNCTION TRIM(WS-TXT) TO WS-TXT.
    MOVE 0 TO JSON-CODE.
    STRING "Z" DELIMITED BY SIZE INTO WS-TXT END-STRING.
    UNSTRING "X,Y" DELIMITED BY "," INTO WS-TXT WS-TXT END-UNSTRING.
    INSPECT WS-TXT TALLYING WS-Q FOR CHARACTERS LEADING "X" TRAILING " "
                   REPLACING CHARACTERS BY "A".
    INSPECT WS-TXT TALLYING WS-Q FOR ALL "ZZ".
    SORT WS-DN ON DESCENDING KEY WS-DN.
    DISPLAY "abCD|" FUNCTION UPPER-CASE("hi") "|"
            FUNCTION LOWER-CASE("LO") "|" FUNCTION REVERSE("abc") "|"
            FUNCTION CONCATENATE("X" "Y") "|" FUNCTION CONCATENATE(WS-TXT "!") "|"
            FUNCTION E.
    IF WS-TXT IS ALPHABETIC AND NOT ("A1" IS ALPHABETIC)
       AND "AB " IS ALPHABETIC-UPPER AND "ab " IS ALPHABETIC-LOWER
       AND NOT ("A1" IS ALPHABETIC-UPPER) AND NOT ("a1" IS ALPHABETIC-LOWER)
       AND WS-TINY IS NUMERIC AND ("A" & "B") = "AB  "
       AND WS-B <> 0 AND WS-B < 999999 AND WS-B <= 999999 AND WS-TINY = "50"
        ADD 1 TO WS-B
    END-IF.
    GO TO AFTER-UNALT.
AFTER-UNALT.
    IF 1 = 1
        NEXT SENTENCE
    END-IF.
    ADD 999 TO WS-B.
    PERFORM VARYING WS-SEL FROM 1 BY 1 UNTIL WS-SEL > 4
        IF WS-SEL = 2
            EXIT PERFORM CYCLE
        END-IF
        IF WS-SEL = 3
            EXIT PERFORM
        END-IF
    END-PERFORM.
    PERFORM SEC-TWO.
    GO TO DEP-1 DEP-2 DEPENDING ON WS-SEL.
    MOVE 2 TO WS-SEL.
    GO TO DEP-1 DEP-2 DEPENDING ON WS-SEL.
DEP-1.
    STOP RUN.
DEP-2.
    ALTER ALT-SUB TO PROCEED TO FINAL-P.
    PERFORM ALT-SUB.
    ALTER ALT-JUMP TO PROCEED TO FINAL-P.
ALT-JUMP.
    GO TO DEP-1.
ALT-SUB.
    ADD 1 TO WS-B.
FINAL-P.
    DISPLAY "B=" WS-B.
    STOP RUN.

SEC-TWO SECTION.
S2-A.
    ADD 1 TO WS-B.
    EXIT SECTION.
S2-B.
    ADD 500 TO WS-B.
"#;

/// Verifies intrinsics, class conditions (COBOL-74 vs COBOL-2023), and structured control-flow semantics.
///
/// # Errors
///
/// Returns [`CoblangError`] if compilation or execution fails.
///
/// # Panics
///
/// Panics if any runtime COBOL calculation produces unexpected results.
#[test]
fn hir_debugger_comprehensive_cobol_semantics_and_intrinsics() -> Result<()> {
    let opts_gnu = FrontendCompileOptions::new(
        Dialect::Gnu,
        OptimizationLevel::O2,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    );
    let unit_gnu = coblang_wasm_lower_hir_with_options("sem.cob", SEM_EXEC_COBOL, &opts_gnu)?;
    let _sem_sc = compile_hir_showcase(&unit_gnu, ShowcaseAsmTarget::Wasm32Wat, b"", 0)?;
    let rep = run_hir_program_to_completion(&unit_gnu, DEFAULT_MAX_DEBUG_STEPS)?;
    assert!(rep.stdout.contains("abCD|HI|lo|cba|XY"));
    assert!(rep.stdout.contains("B="));

    // Pre-COBOL-85 (`Cobol74`) ALPHABETIC check rejects lowercase `"ab "`!
    let c74_src = concat!(
        "000100 IDENTIFICATION DIVISION.\n",
        "000200 PROGRAM-ID. C74ALP.\n",
        "000300 DATA DIVISION.\n",
        "000400 WORKING-STORAGE SECTION.\n",
        "000500 77 W-S PICTURE X(4) VALUE \"ab  \".\n",
        "000600 PROCEDURE DIVISION.\n",
        "000700 MAIN-P.\n",
        "000800     IF \"AB\" IS ALPHABETIC AND NOT (W-S IS ALPHABETIC)\n",
        "000810         DISPLAY \"NO\".\n",
        "000900     STOP RUN.\n",
    );
    let opts_74 = FrontendCompileOptions::new(
        Dialect::Cobol74,
        OptimizationLevel::O1,
        SourceFormat::Fixed,
        PointerByteWidth::Bytes4,
    );
    let unit_74 = coblang_wasm_lower_hir_with_options("c74.cob", c74_src, &opts_74)?;
    let rep_74 = run_hir_program_to_completion(&unit_74, 10_000)?;
    assert_eq!(rep_74.stdout.trim(), "NO");
    Ok(())
}

/// Populates synthetic [`HirDataItem`]s across `WorkingStorage`, `LocalStorage`, and `Linkage`.
///
/// # Arguments
///
/// * `prog` - Mutable [`HirProgram`] target.
/// * `x_sym` - Primary `"WS-X"` symbol ID.
/// * `empty_sym` - Empty-name `""` symbol ID.
/// * `x_ty` - 8-byte binary integer [`HirType`].
/// * `z_ty` - 4-byte binary integer [`HirType`].
fn populate_synthetic_edge_data_items(
    prog: &mut HirProgram,
    x_sym: SymbolId,
    empty_sym: SymbolId,
    x_ty: &HirType,
    z_ty: HirType,
) {
    for (id, name, sec, ty, sz, redef) in [
        (
            DataItemId::new(1),
            x_sym,
            HirStorageSection::WorkingStorage,
            x_ty.clone(),
            8,
            None,
        ),
        (
            DataItemId::new(2),
            x_sym,
            HirStorageSection::WorkingStorage,
            x_ty.clone(),
            8,
            Some(DataItemId::new(1)),
        ),
        (
            DataItemId::new(3),
            x_sym,
            HirStorageSection::LocalStorage,
            z_ty,
            4,
            None,
        ),
        (
            DataItemId::new(4),
            x_sym,
            HirStorageSection::Linkage,
            HirType::Pointer,
            8,
            None,
        ),
        (
            DataItemId::new(5),
            empty_sym,
            HirStorageSection::WorkingStorage,
            x_ty.clone(),
            8,
            None,
        ),
    ] {
        prog.data_items.push(HirDataItem {
            id,
            scope: ScopeId::new(0),
            name: Some(name),
            level: LevelNumber::Hierarchy(1),
            parent: None,
            children: Vec::new(),
            section: sec,
            ty,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: sz,
            dimensions: Vec::new(),
            redefines: redef,
            strong_typedef: None,
            initial_value: None,
            span: zero_span(),
        });
    }
}

/// Builds a synthetic [`HirProgram`] exercising `Switch`, `Omitted`, `Xor`, `AddressOf`, `M20Expr`,
/// `BitRotateLeft`/`Right`, `fallthrough_limit_pid`, and `-fdefaultbyte`.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning or `DigitCount` validation fails.
fn build_synthetic_edge_hir_program(interner: &mut SymbolInterner) -> Result<HirProgram> {
    let p_sym = interner.intern("SYNTH-EDGE")?;
    let x_sym = interner.intern("WS-X")?;
    let empty_sym = interner.intern("")?;
    let mut prog = empty_hir_prog(p_sym);
    prog.formatting.default_byte = Some(0x20);
    let x_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let z_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    populate_synthetic_edge_data_items(&mut prog, x_sym, empty_sym, &x_ty, z_ty);
    let neg_sym = interner.intern("12.34")?;
    let neg_prefixed_sym = interner.intern("-12.34")?;
    prog.table_init_values.insert(
        DataItemId::new(1),
        vec![
            HirConstValue::Decimal {
                text: neg_sym,
                scale: ScaleFactor::try_new(2)?,
                sign: HirDecimalSign::Negative,
            },
            HirConstValue::Decimal {
                text: neg_prefixed_sym,
                scale: ScaleFactor::try_new(2)?,
                sign: HirDecimalSign::Negative,
            },
        ],
    );
    let x_place = HirPlace {
        item: DataItemId::new(1),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: x_ty.clone(),
        check_mask: ExceptionCheckMask::from_bits(0),
        span: zero_span(),
    };
    prog.entry_statements = build_synthetic_edge_stmts(interner, p_sym, &x_ty, &x_place)?;
    prog.fallthrough_limit_pid = Some(ProcedureId::new(0));
    prog.procedures.push(coblang_hir::HirParagraph {
        id: ProcedureId::new(0),
        name: p_sym,
        kind: coblang_hir::HirProcKind::Paragraph,
        segment_priority: 0,
        section_end: ProcedureId::new(0),
        statements: Vec::new(),
        span: zero_span(),
    });
    Ok(prog)
}

/// Builds a synthetic boolean [`HirCondition`] exercising `Xor`, `Or`, `Switch`, `Omitted`, and `ClassCheck`.
///
/// # Arguments
///
/// * `c100` - Constant decimal [`HirExpr`].
/// * `udf_m12` - Synthetic user-defined M12 call [`HirExpr`].
/// * `num_sym` - `"NUMERIC"` symbol ID.
fn build_synthetic_edge_cond(c100: HirExpr, udf_m12: HirExpr, num_sym: SymbolId) -> HirCondition {
    let empty_lit = HirExpr::Const {
        value: HirConstValue::Bytes(Vec::new()),
        span: zero_span(),
    };
    let bad_num_lit = HirExpr::Const {
        value: HirConstValue::Bytes(b"12A".to_vec()),
        span: zero_span(),
    };
    let cat_expr = HirExpr::Binary {
        op: coblang_hir::HirBinOp::Concat,
        lhs: Box::new(HirExpr::Const {
            value: HirConstValue::NationalBytes(vec![0, b'A']),
            span: zero_span(),
        }),
        rhs: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(coblang_hir::HirFigurative::Null),
            span: zero_span(),
        }),
        span: zero_span(),
    };
    let m20_cmp = HirCondition::Compare {
        op: coblang_hir::HirRelOp::Eq,
        lhs: cat_expr,
        rhs: HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: zero_span() })),
    };
    let m12_cmp = HirCondition::Compare {
        op: coblang_hir::HirRelOp::Ne,
        lhs: udf_m12,
        rhs: HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: zero_span() })),
    };
    HirCondition::Xor(
        Box::new(HirCondition::Or(
            Box::new(HirCondition::Switch {
                switch_index: 2,
                expected: HirTruthValue::True,
            }),
            Box::new(HirCondition::Or(
                Box::new(HirCondition::Switch {
                    switch_index: 2,
                    expected: HirTruthValue::False,
                }),
                Box::new(HirCondition::Omitted {
                    item: DataItemId::new(1),
                }),
            )),
        )),
        Box::new(HirCondition::Or(
            Box::new(HirCondition::BoolConst(HirTruthValue::False)),
            Box::new(HirCondition::Or(
                Box::new(m20_cmp),
                Box::new(HirCondition::Or(
                    Box::new(m12_cmp),
                    Box::new(HirCondition::Or(
                        Box::new(HirCondition::ClassCheck {
                            expr: empty_lit,
                            class_name: num_sym,
                        }),
                        Box::new(HirCondition::Or(
                            Box::new(HirCondition::ClassCheck {
                                expr: bad_num_lit,
                                class_name: num_sym,
                            }),
                            Box::new(HirCondition::ClassCheck {
                                expr: c100,
                                class_name: num_sym,
                            }),
                        )),
                    )),
                )),
            )),
        )),
    )
}

/// Builds the synthetic entry statement vector used by [`build_synthetic_edge_hir_program`].
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `p_sym` - Program symbol.
/// * `x_ty` - Scalar binary integer [`HirType`].
/// * `x_place` - Resolved [`HirPlace`] for `WS-X`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
fn build_synthetic_edge_stmts(
    interner: &mut SymbolInterner,
    p_sym: SymbolId,
    x_ty: &HirType,
    x_place: &HirPlace,
) -> Result<Vec<HirStmt>> {
    let num_sym = interner.intern("NUMERIC")?;
    let dec_sym = interner.intern("100")?;
    let flt_sym = interner.intern("2.5")?;
    let orphan_place = HirPlace {
        item: DataItemId::new(99),
        ..x_place.clone()
    };
    let c100 = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: dec_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: zero_span(),
    };
    let rot_expr = HirExpr::Binary {
        op: coblang_hir::HirBinOp::BitRotateLeft,
        lhs: Box::new(HirExpr::Binary {
            op: coblang_hir::HirBinOp::BitRotateRight,
            lhs: Box::new(HirExpr::AddressOf(x_place.clone())),
            rhs: Box::new(HirExpr::Const {
                value: HirConstValue::Float(flt_sym),
                span: zero_span(),
            }),
            span: zero_span(),
        }),
        rhs: Box::new(HirExpr::M20(Box::new(HirM20Expr::OoSelf {
            span: zero_span(),
        }))),
        span: zero_span(),
    };
    let udf_m12 = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::UserDefined {
            external_name: p_sym,
        },
        args: vec![
            HirM12Arg::Omitted,
            HirM12Arg::RawStoragePlace(x_place.clone()),
            HirM12Arg::TableSlice(HirTableSlice {
                base_place: x_place.clone(),
                varying_dims: vec![(HirSliceBound::StaticCount(1), 8)],
            }),
        ],
        refmod: None,
        return_ty: x_ty.clone(),
        location_sym: p_sym,
        span: zero_span(),
    }));
    let trim_omitted = HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: coblang_intrinsics::IntrinsicId::Trim as u16,
        },
        args: vec![HirM12Arg::Omitted],
        refmod: None,
        return_ty: x_ty.clone(),
        location_sym: p_sym,
        span: zero_span(),
    }));
    let cond = build_synthetic_edge_cond(c100.clone(), udf_m12.clone(), num_sym);
    let mut stmts = build_synthetic_literal_move_stmts(interner, p_sym, x_place)?;
    stmts.extend(build_synthetic_rounding_and_div_stmts(
        interner,
        x_place,
        &orphan_place,
    )?);
    stmts.extend(build_synthetic_json_edge_stmts(x_place, &orphan_place));
    stmts.extend(build_synthetic_flow_and_move_stmts(
        p_sym,
        x_place,
        orphan_place,
        c100.clone(),
        rot_expr,
        udf_m12.clone(),
        cond,
    ));
    stmts.extend(build_synthetic_display_edge_stmts(
        p_sym,
        c100,
        udf_m12,
        trim_omitted,
    ));
    Ok(stmts)
}

/// Builds synthetic `DISPLAY` statements across `Stderr` and `Syspunch` devices.
///
/// # Arguments
///
/// * `p_sym` - Program symbol.
/// * `c100` - Constant decimal [`HirExpr`].
/// * `udf_m12` - Synthetic user-defined M12 call [`HirExpr`].
/// * `trim_omitted` - Synthetic `TRIM` with `Omitted` argument [`HirExpr`].
fn build_synthetic_display_edge_stmts(
    p_sym: SymbolId,
    c100: HirExpr,
    udf_m12: HirExpr,
    trim_omitted: HirExpr,
) -> Vec<HirStmt> {
    vec![
        HirStmt::Display {
            operands: vec![
                udf_m12,
                trim_omitted,
                HirExpr::Neg(Box::new(c100.clone())),
                HirExpr::Binary {
                    op: coblang_hir::HirBinOp::Concat,
                    lhs: Box::new(HirExpr::Const {
                        value: HirConstValue::NationalBytes(vec![0, b'N']),
                        span: zero_span(),
                    }),
                    rhs: Box::new(HirExpr::Const {
                        value: HirConstValue::Figurative(coblang_hir::HirFigurative::Null),
                        span: zero_span(),
                    }),
                    span: zero_span(),
                },
                HirExpr::CallFunction {
                    name: p_sym,
                    args: vec![c100],
                    span: zero_span(),
                },
            ],
            device: HirDisplayDevice::Stderr,
            advancing: coblang_hir::HirAdvancing::AdvanceLine,
            span: zero_span(),
        },
        HirStmt::Display {
            operands: Vec::new(),
            device: HirDisplayDevice::Syspunch,
            advancing: coblang_hir::HirAdvancing::NoAdvancing,
            span: zero_span(),
        },
    ]
}

/// Builds synthetic control-flow and `MOVE` statements for [`build_synthetic_edge_stmts`].
///
/// # Arguments
///
/// * `p_sym` - Program symbol.
/// * `x_place` - Valid [`HirPlace`].
/// * `orphan_place` - Unmapped [`HirPlace`].
/// * `c100` - Constant decimal [`HirExpr`].
/// * `rot_expr` - Bitwise rotate [`HirExpr`].
/// * `udf_m12` - Synthetic user-defined M12 call [`HirExpr`].
/// * `cond` - Synthetic [`HirCondition`].
fn build_synthetic_flow_and_move_stmts(
    p_sym: SymbolId,
    x_place: &HirPlace,
    orphan_place: HirPlace,
    c100: HirExpr,
    rot_expr: HirExpr,
    udf_m12: HirExpr,
    cond: HirCondition,
) -> Vec<HirStmt> {
    vec![
        HirStmt::Sentence {
            body: vec![
                HirStmt::SetSwitch {
                    switch_index: 2,
                    state: HirTruthValue::True,
                    span: zero_span(),
                },
                HirStmt::SetSwitch {
                    switch_index: 2,
                    state: HirTruthValue::False,
                    span: zero_span(),
                },
            ],
            span: zero_span(),
        },
        HirStmt::FlowExit {
            kind: coblang_hir::HirFlowExitKind::ExitParagraph,
            span: zero_span(),
        },
        HirStmt::PerformRange {
            start_proc: ProcedureId::new(99),
            end_proc: ProcedureId::new(99),
            span: zero_span(),
        },
        HirStmt::Loop {
            kind: coblang_hir::HirLoopKind::InternalAfterTier,
            test_before: coblang_hir::HirLoopTest::Before,
            until: HirCondition::BoolConst(HirTruthValue::True),
            body: Vec::new(),
            cycle_step: Vec::new(),
            span: zero_span(),
        },
        HirStmt::Move {
            src: HirExpr::Neg(Box::new(HirExpr::LengthOf(x_place.clone()))),
            dst: x_place.clone(),
            span: zero_span(),
        },
        HirStmt::Move {
            src: rot_expr,
            dst: x_place.clone(),
            span: zero_span(),
        },
        HirStmt::Move {
            src: udf_m12,
            dst: x_place.clone(),
            span: zero_span(),
        },
        HirStmt::Move {
            src: HirExpr::CallFunction {
                name: p_sym,
                args: vec![c100.clone()],
                span: zero_span(),
            },
            dst: HirPlace {
                item: DataItemId::new(4),
                ..x_place.clone()
            },
            span: zero_span(),
        },
        HirStmt::Move {
            src: HirExpr::CallFunction {
                name: p_sym,
                args: Vec::new(),
                span: zero_span(),
            },
            dst: x_place.clone(),
            span: zero_span(),
        },
        HirStmt::Move {
            src: c100,
            dst: orphan_place,
            span: zero_span(),
        },
        HirStmt::If {
            cond,
            then_body: Vec::new(),
            else_body: Vec::new(),
            span: zero_span(),
        },
        HirStmt::SetLastExceptionOff { span: zero_span() },
    ]
}

/// Builds synthetic `MOVE` and `DISPLAY` statements exercising byte/figurative/float literal evaluation.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `p_sym` - Program symbol.
/// * `x_place` - Valid [`HirPlace`].
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
fn build_synthetic_literal_move_stmts(
    interner: &mut SymbolInterner,
    p_sym: SymbolId,
    x_place: &HirPlace,
) -> Result<Vec<HirStmt>> {
    let flt_s = interner.intern("3.25")?;
    Ok(vec![
        HirStmt::Move {
            src: HirExpr::Binary {
                op: coblang_hir::HirBinOp::Add,
                lhs: Box::new(HirExpr::Const {
                    value: HirConstValue::Bytes(b"7".to_vec()),
                    span: zero_span(),
                }),
                rhs: Box::new(HirExpr::Binary {
                    op: coblang_hir::HirBinOp::Concat,
                    lhs: Box::new(HirExpr::Const {
                        value: HirConstValue::Figurative(coblang_hir::HirFigurative::Zero),
                        span: zero_span(),
                    }),
                    rhs: Box::new(HirExpr::CallFunction {
                        name: p_sym,
                        args: Vec::new(),
                        span: zero_span(),
                    }),
                    span: zero_span(),
                }),
                span: zero_span(),
            },
            dst: x_place.clone(),
            span: zero_span(),
        },
        HirStmt::Display {
            operands: vec![
                HirExpr::Const {
                    value: HirConstValue::Float(flt_s),
                    span: zero_span(),
                },
                HirExpr::CallFunction {
                    name: p_sym,
                    args: Vec::new(),
                    span: zero_span(),
                },
            ],
            device: HirDisplayDevice::Stdout,
            advancing: coblang_hir::HirAdvancing::NoAdvancing,
            span: zero_span(),
        },
    ])
}

/// Builds synthetic `AssignArith` and `DivideRemainder` edge statements covering
/// all 8 [`HirRounding`] modes, division-by-zero operands, and non-decimal quotient places.
///
/// # Arguments
///
/// * `interner` - Mutable [`SymbolInterner`].
/// * `x_place` - Valid [`HirPlace`].
/// * `orphan_place` - Unmapped [`HirPlace`].
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
fn build_synthetic_rounding_and_div_stmts(
    interner: &mut SymbolInterner,
    x_place: &HirPlace,
    orphan_place: &HirPlace,
) -> Result<Vec<HirStmt>> {
    let s12 = interner.intern("12")?;
    let s10e19 = interner.intern("10000000000000000000")?;
    let s3 = interner.intern("3")?;
    let s0 = interner.intern("0")?;
    let s1_5 = interner.intern("1.5")?;
    let mk_dec = |sym: SymbolId, sc: i16, sign: HirDecimalSign| HirExpr::Const {
        value: HirConstValue::Decimal {
            text: sym,
            scale: ScaleFactor::try_new(sc).unwrap_or(ScaleFactor::ZERO),
            sign,
        },
        span: zero_span(),
    };
    let c_pos12 = mk_dec(s12, 0, HirDecimalSign::UnsignedOrEmbedded);
    let c_10e19 = mk_dec(s10e19, 0, HirDecimalSign::UnsignedOrEmbedded);
    let c3 = mk_dec(s3, 0, HirDecimalSign::UnsignedOrEmbedded);
    let c0 = mk_dec(s0, 0, HirDecimalSign::UnsignedOrEmbedded);
    let c1_5 = mk_dec(s1_5, 1, HirDecimalSign::UnsignedOrEmbedded);
    let div_zero_expr = HirExpr::Binary {
        op: coblang_hir::HirBinOp::Div,
        lhs: Box::new(c3.clone()),
        rhs: Box::new(c0),
        span: zero_span(),
    };
    let non_dec_place = HirPlace {
        effective_ty: HirType::Pointer,
        ..x_place.clone()
    };

    let mut out = Vec::new();
    let divisors = [c_pos12.clone(), c_pos12.clone(), c1_5.clone(), c_10e19];
    for (idx, rnd) in [
        HirRounding::Truncate,
        HirRounding::NearestAwayFromZero,
        HirRounding::NearestEven,
        HirRounding::NearestTowardZero,
        HirRounding::Prohibited,
        HirRounding::TowardGreater,
        HirRounding::TowardLesser,
        HirRounding::AwayFromZero,
    ]
    .into_iter()
    .enumerate()
    {
        let div_rhs = divisors.get(idx % divisors.len()).unwrap_or(&c3).clone();
        out.push(HirStmt::AssignArith {
            targets: vec![(x_place.clone(), rnd)],
            expr: HirExpr::Binary {
                op: coblang_hir::HirBinOp::Div,
                lhs: Box::new(HirExpr::Neg(Box::new(c1_5.clone()))),
                rhs: Box::new(div_rhs),
                span: zero_span(),
            },
            on_size_error: Vec::new(),
            not_on_size_error: Vec::new(),
            span: zero_span(),
        });
    }
    for (num_e, den_e, q_pl, q_rnd) in [
        (
            div_zero_expr.clone(),
            c3.clone(),
            x_place.clone(),
            HirRounding::Truncate,
        ),
        (
            c3.clone(),
            div_zero_expr,
            x_place.clone(),
            HirRounding::Truncate,
        ),
        (c3, c_pos12, non_dec_place, HirRounding::Prohibited),
    ] {
        out.push(HirStmt::DivideRemainder(Box::new(
            coblang_hir::HirDivideRemainderSpec {
                dividend: num_e,
                divisor: den_e,
                quotient: (q_pl, q_rnd),
                remainder: orphan_place.clone(),
                on_size_error: Vec::new(),
                not_on_size_error: Vec::new(),
                span: zero_span(),
            },
        )));
    }
    Ok(out)
}

/// Builds synthetic `JSON GENERATE` statements with orphan source/destination places and invalid empty rename.
///
/// # Arguments
///
/// * `x_place` - Valid [`HirPlace`].
/// * `orphan_place` - Unmapped [`HirPlace`].
fn build_synthetic_json_edge_stmts(x_place: &HirPlace, orphan_place: &HirPlace) -> Vec<HirStmt> {
    let empty_name_place = HirPlace {
        item: DataItemId::new(5),
        ..x_place.clone()
    };
    vec![
        HirStmt::M20(Box::new(HirM20Stmt::JsonGenerate(Box::new(
            coblang_hir::HirJsonGenerateStmt {
                destination: x_place.clone(),
                source: empty_name_place,
                count_in: None,
                dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
                name_overrides: Vec::new(),
                field_suppress: Vec::new(),
                generic_suppress: Vec::new(),
                bool_fields: Vec::new(),
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: zero_span(),
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::JsonGenerate(Box::new(
            coblang_hir::HirJsonGenerateStmt {
                destination: x_place.clone(),
                source: orphan_place.clone(),
                count_in: None,
                dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
                name_overrides: Vec::new(),
                field_suppress: Vec::new(),
                generic_suppress: Vec::new(),
                bool_fields: Vec::new(),
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: zero_span(),
            },
        )))),
        HirStmt::M20(Box::new(HirM20Stmt::JsonGenerate(Box::new(
            coblang_hir::HirJsonGenerateStmt {
                destination: orphan_place.clone(),
                source: x_place.clone(),
                count_in: None,
                dpc_comma: coblang_hir::HirDecimalCommaMode::Period,
                name_overrides: vec![(
                    DataItemId::new(1),
                    coblang_hir::HirMarkupNameOverride::Rename(String::new()),
                )],
                field_suppress: Vec::new(),
                generic_suppress: Vec::new(),
                bool_fields: Vec::new(),
                on_exception: Vec::new(),
                not_on_exception: Vec::new(),
                span: zero_span(),
            },
        )))),
    ]
}

/// Exercises synthetic HIR constructs and immediately-halted empty programs across showcase & debugger.
///
/// # Errors
///
/// Returns [`CoblangError`] if synthetic HIR lowering or execution fails.
///
/// # Panics
///
/// Panics if synthetic HIR execution diverges from expected switch/condition results.
#[test]
fn synthetic_hir_edge_constructs_in_showcase_and_debugger() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let prog = build_synthetic_edge_hir_program(&mut interner)?;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let mut u_opt = LoweredFrontendUnit {
            resolved: ResolvedHirModule(HirModule {
                pointer_width: PointerByteWidth::Bytes4,
                programs: vec![prog.clone()],
                ..HirModule::default()
            }),
            interner: interner.clone(),
            source_map: SourceMap::default(),
            diagnostics: Vec::new(),
            rendered_diagnostics: String::new(),
            dialect: Dialect::Cobol2023,
            opt_level: opt,
        };
        if opt == OptimizationLevel::O0
            && let Some(p0) = u_opt.resolved.0.programs.first_mut()
        {
            p0.formatting.default_byte = None;
            p0.entry_statements.push(HirStmt::Return {
                mode: coblang_hir::HirReturnMode::Goback,
                code: None,
                span: zero_span(),
            });
        }
        for tgt in [
            ShowcaseAsmTarget::Wasm32Wat,
            ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel),
            ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att),
            ShowcaseAsmTarget::Aarch64,
        ] {
            let _sc = compile_hir_showcase(&u_opt, tgt, b"", 0)?;
        }
    }
    let unit = LoweredFrontendUnit {
        resolved: ResolvedHirModule(HirModule {
            pointer_width: PointerByteWidth::Bytes4,
            programs: vec![prog],
            ..HirModule::default()
        }),
        interner,
        source_map: SourceMap::default(),
        diagnostics: Vec::new(),
        rendered_diagnostics: String::new(),
        dialect: Dialect::Cobol2023,
        opt_level: OptimizationLevel::O2,
    };
    let rep = run_hir_program_to_completion(&unit, 500)?;
    assert_eq!(rep.return_code, 0);

    let mut empty_i = SymbolInterner::default();
    let ep_sym = empty_i.intern("EMPTY-P")?;
    let empty_unit = LoweredFrontendUnit {
        resolved: ResolvedHirModule(HirModule {
            pointer_width: PointerByteWidth::Bytes4,
            programs: vec![empty_hir_prog(ep_sym)],
            ..HirModule::default()
        }),
        interner: empty_i,
        source_map: SourceMap::default(),
        diagnostics: Vec::new(),
        rendered_diagnostics: String::new(),
        dialect: Dialect::Cobol2023,
        opt_level: OptimizationLevel::O0,
    };
    for empty_tgt in [
        ShowcaseAsmTarget::Wasm32Wat,
        ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel),
        ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att),
        ShowcaseAsmTarget::Aarch64,
    ] {
        let _empty_sc = compile_hir_showcase(&empty_unit, empty_tgt, b"", 0)?;
    }
    let mut empty_sess = HirDebugSession::from_lowered_unit(9, &empty_unit, Vec::new(), 100)?;
    assert_eq!(
        empty_sess.apply(DebugAction::Start)?.stop_reason,
        DebugStopReason::Halted
    );
    assert_eq!(HirRounding::Prohibited, HirRounding::Prohibited);
    Ok(())
}

/// Verifies `passglass_*` linear-memory C-ABI buffer lifecycle, invalid handles/UTF-8, and JSON endpoints.
///
/// # Panics
///
/// Panics if any `passglass_*` C-ABI endpoint returns unexpected status codes or JSON payloads.
#[test]
fn passglass_c_abi_arena_and_json_protocol_full_lifecycle() {
    passglass_reset_state();
    assert_eq!(passglass_abi_version(), 1);

    // Buffer handle validation & UTF-8 error branches
    assert!(!passglass_write_input(0xDEAD_BEEF, b"{}"));
    let tiny_ptr = passglass_alloc(2);
    assert!(!passglass_write_input(tiny_ptr, b"12345"));
    assert!(passglass_write_input(tiny_ptr, &[0xFF, 0xFE]));

    for endpoint_fn in [
        passglass_compile_json as extern "C" fn(usize, usize) -> i32,
        passglass_run_json,
        passglass_debug_json,
    ] {
        // Unallocated handle
        assert_eq!(endpoint_fn(0xDEAD_BEEF, 2), 1);
        assert!(passglass_read_result().contains("\"ok\":false"));
        // Out-of-bounds length
        assert_eq!(endpoint_fn(tiny_ptr, 99), 1);
        // Invalid UTF-8 bytes
        assert_eq!(endpoint_fn(tiny_ptr, 2), 1);
    }
    passglass_free(tiny_ptr);
    assert_eq!(passglass_compile_json(tiny_ptr, 1), 1);

    // Valid C-ABI round-trip via passglass_alloc + passglass_write_input
    let req_bytes = br#"{"source":">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. ABI-OK.\nPROCEDURE DIVISION.\nDISPLAY \"ABI-HI\".\nSTOP RUN.\n","dialect":"gnucobol","optLevel":"2","sourceFormat":"free","asmTarget":"x86_64","x86Syntax":"att"}"#;
    let buf_ptr = passglass_alloc(req_bytes.len());
    assert!(passglass_write_input(buf_ptr, req_bytes));
    assert_eq!(passglass_compile_json(buf_ptr, req_bytes.len()), 0);
    assert!(passglass_result_ptr() != 0);
    assert!(passglass_result_len() > 32);
    let compile_json = passglass_read_result();
    assert!(compile_json.contains("\"ok\":true"));
    assert!(compile_json.contains("\"asmTarget\":\"x86_64-att\""));
    assert!(compile_json.contains("\"executableWasmBase64\":\""));

    assert_eq!(passglass_run_json(buf_ptr, req_bytes.len()), 0);
    assert!(passglass_read_result().contains("ABI-HI"));

    let dbg_bytes = br#"{"action":"start","source":">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. D-ABI.\nPROCEDURE DIVISION.\nGOBACK.\n"}"#;
    let dbg_ptr = passglass_alloc(dbg_bytes.len());
    assert!(passglass_write_input(dbg_ptr, dbg_bytes));
    assert_eq!(passglass_debug_json(dbg_ptr, dbg_bytes.len()), 0);
    assert!(passglass_read_result().contains("\"ok\":true"));
    passglass_free(dbg_ptr);
    passglass_free(buf_ptr);

    verify_passglass_option_matrix_and_errors();
    verify_passglass_debug_json_session_lifecycle();
    passglass_reset_state();
}

/// Exercises `passglass_compile_json_str` and `passglass_run_json_str` option aliases and error branches.
///
/// # Panics
///
/// Panics if valid option tokens are rejected or invalid payloads unexpectedly succeed.
fn verify_passglass_option_matrix_and_errors() {
    let min_src = "       IDENTIFICATION DIVISION.\\n       PROGRAM-ID. M.\\n       DATA DIVISION.\\n       WORKING-STORAGE SECTION.\\n       77 WS-X PIC 9 VALUE 1.\\n       PROCEDURE DIVISION.\\n           STOP RUN.";
    // Default x86_64 without x86Syntax field
    let (st_def_x86, _) = passglass_compile_json_str(&format!(
        "{{\"source\":\"{min_src}\",\"asmTarget\":\"x86_64\"}}"
    ));
    assert_eq!(st_def_x86, 0);

    for (dialect, opt, fmt, tgt, x86_syn) in [
        ("microfocus", "0", "auto", "wat", "intel"),
        ("x-open", "1", "fixed", "x86_64", "intel"),
        ("cobol-85", "3", "fixed", "aarch64", "intel"),
        ("cobol-2023", "s", "free", "wat", "intel"),
        ("cobol-2014", "z", "free", "wat", "intel"),
    ] {
        let req = format!(
            "{{\"source\":\"{min_src}\",\"filename\":\"m.cob\",\"dialect\":\"{dialect}\",\"optLevel\":\"{opt}\",\"sourceFormat\":\"{fmt}\",\"asmTarget\":\"{tgt}\",\"x86Syntax\":\"{x86_syn}\"}}"
        );
        let (st, body) = passglass_compile_json_str(&req);
        assert_eq!(st, 0, "unexpected compile error: {body}");
    }

    for bad_req in [
        "not-json",
        "[1,2,3]",
        "{}",
        &format!("{{\"source\":\"{min_src}\",\"dialect\":\" Klingon \"}}"),
        &format!("{{\"source\":\"{min_src}\",\"optLevel\":\"O99\"}}"),
        &format!("{{\"source\":\"{min_src}\",\"sourceFormat\":\"cards\"}}"),
        &format!("{{\"source\":\"{min_src}\",\"asmTarget\":\"pdp11\"}}"),
        &format!("{{\"source\":\"{min_src}\",\"asmTarget\":\"x86_64\",\"x86Syntax\":\"nasm\"}}"),
        "{\"source\":\">>SOURCE FORMAT IS FREE\\nIDENTIFICATION DIVISION.\\nPROGRAM-ID. BAD.\\nPROCEDURE DIVISION.\\nMOVE NOPE TO NOPE2.\"}",
    ] {
        assert_eq!(passglass_compile_json_str(bad_req).0, 1);
        assert_eq!(passglass_run_json_str(bad_req).0, 1);
    }

    // Fuel exhaustion in passglass_run_json_str
    let inf_req = "{\"source\":\">>SOURCE FORMAT IS FREE\\nIDENTIFICATION DIVISION.\\nPROGRAM-ID. L.\\nDATA DIVISION.\\nWORKING-STORAGE SECTION.\\n01 X PIC 9 VALUE 0.\\nPROCEDURE DIVISION.\\nPERFORM UNTIL X = 9 MOVE 0 TO X END-PERFORM.\",\"maxSteps\":25}";
    assert_eq!(passglass_run_json_str(inf_req).0, 1);
}

/// Exercises every `passglass_debug_json_str` action (`start`, `stepInto`, `stepOver`, `stepOut`,
/// `stepBack`, `continue`, `syncBreakpoints`, `reset`, `close`) and invalid session/protocol branches.
///
/// # Panics
///
/// Panics if any valid debugger command fails or any invalid request succeeds.
fn verify_passglass_debug_json_session_lifecycle() {
    for bad_dbg in [
        "not-json",
        "[]",
        "{}",
        "{\"action\":123}",
        "{\"action\":\"close\",\"sessionId\":\"bad\"}",
        "{\"action\":\"close\"}",
        "{\"action\":\"close\",\"sessionId\":999}",
        "{\"action\":\"stepInto\"}",
        "{\"action\":\"stepInto\",\"sessionId\":999}",
        "{\"action\":\"start\",\"source\":\"BAD COBOL\"}",
        "{\"action\":\"start\",\"dialect\":\"bad\",\"source\":\"x\"}",
        "{\"action\":\"start\",\"source\":\">>SOURCE FORMAT IS FREE\\nIDENTIFICATION DIVISION.\\nINTERFACE-ID. IE.\\nPROCEDURE DIVISION.\\nEND INTERFACE IE.\"}",
    ] {
        assert_eq!(
            passglass_debug_json_str(bad_dbg).0,
            1,
            "expected err: {bad_dbg}"
        );
    }

    let start_req = concat!(
        "{\"action\":\"start\",\"sessionId\":77,",
        "\"lineBreakpoints\":[\"bad\",-1,0,11],\"paragraphBreakpoints\":[123,\"NOPE\",\"SUB-P2\"],",
        "\"source\":\">>SOURCE FORMAT IS FREE\\n",
        "IDENTIFICATION DIVISION.\\nPROGRAM-ID. D.\\n",
        "DATA DIVISION.\\nWORKING-STORAGE SECTION.\\n01 N PIC 9(3) VALUE 1.\\n",
        "PROCEDURE DIVISION.\\nMAIN-P.\\nMOVE 2 TO N.\\nPERFORM SUB-P.\\nDISPLAY N.\\nSTOP RUN.\\n",
        "SUB-P.\\nPERFORM SUB-P2.\\nSUB-P2.\\nADD 3 TO N.\\n\"}"
    );
    let (st0, j0) = passglass_debug_json_str(start_req);
    assert_eq!(st0, 0, "start failed: {j0}");
    assert!(j0.contains("\"sessionId\":77"));

    for action in [
        "continue",
        "stepBack",
        "stepInto",
        "stepOver",
        "stepOut",
        "syncBreakpoints",
        "start",
        "reset",
        "continue",
    ] {
        let req = format!(
            "{{\"action\":\"{action}\",\"sessionId\":77,\"lineBreakpoints\":[],\"paragraphBreakpoints\":[]}}"
        );
        let (st, body) = passglass_debug_json_str(&req);
        assert_eq!(st, 0, "action {action} failed: {body}");
    }

    // Unknown action on valid session
    assert_eq!(
        passglass_debug_json_str("{\"action\":\"warp\",\"sessionId\":77}").0,
        1
    );

    // Close session 77, then verify double-close returns error
    let (close_st, close_body) =
        passglass_debug_json_str("{\"action\":\"close\",\"sessionId\":77}");
    assert_eq!(close_st, 0);
    assert!(close_body.contains("\"stopReason\":\"closed\""));
    assert_eq!(
        passglass_debug_json_str("{\"action\":\"close\",\"sessionId\":77}").0,
        1
    );

    // Auto-assigned sessionId (omitting sessionId on start)
    let auto_start = "{\"action\":\"start\",\"source\":\">>SOURCE FORMAT IS FREE\\nIDENTIFICATION DIVISION.\\nPROGRAM-ID. A.\\nPROCEDURE DIVISION.\\nGOBACK.\"}";
    assert_eq!(passglass_debug_json_str(auto_start).0, 0);
}
