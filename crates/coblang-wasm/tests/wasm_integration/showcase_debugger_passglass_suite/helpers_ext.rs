//! Shared test helper functions `helpers_ext` for `showcase_debugger_passglass_suite`.

use super::*;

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
pub(super) fn build_synthetic_edge_stmts(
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
pub(super) fn build_synthetic_display_edge_stmts(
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
pub(super) fn build_synthetic_flow_and_move_stmts(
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
pub(super) fn build_synthetic_literal_move_stmts(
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
pub(super) fn build_synthetic_rounding_and_div_stmts(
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
pub(super) fn build_synthetic_json_edge_stmts(
    x_place: &HirPlace,
    orphan_place: &HirPlace,
) -> Vec<HirStmt> {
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

/// Exercises `passglass_compile_json_str` and `passglass_run_json_str` option aliases and error branches.
///
/// # Panics
///
/// Panics if valid option tokens are rejected or invalid payloads unexpectedly succeed.
pub(super) fn verify_passglass_option_matrix_and_errors() {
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
pub(super) fn verify_passglass_debug_json_session_lifecycle() {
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
