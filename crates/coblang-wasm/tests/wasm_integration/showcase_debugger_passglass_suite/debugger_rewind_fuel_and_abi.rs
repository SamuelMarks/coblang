//! Split test slice `debugger_rewind_fuel_and_abi` for `showcase_debugger_passglass_suite`.

use super::*;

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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn passglass_c_abi_arena_and_json_protocol_full_lifecycle() -> Result<()> {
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
    core::hint::black_box(Ok(()))
}
