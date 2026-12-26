//! Modularized integration tests for `showcase_debugger_passglass_suite`.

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
use std::collections::BTreeMap;

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;
/// Child test slice `debugger_rewind_fuel_and_abi`.
mod debugger_rewind_fuel_and_abi;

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
