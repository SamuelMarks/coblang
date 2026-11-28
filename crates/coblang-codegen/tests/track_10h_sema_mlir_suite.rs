//! In-process `coblang-sema` and `coblang-mlir` integration coverage tests for Track `10H`
//! (`lower_m12`, `lower_m13`, `m09a_verbs`, `m8_flow`, `m9_tables`, `intrinsics`, and `m13_exceptions`).

use std::collections::BTreeMap;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileId, LevelNumber,
    ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId, SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    BoundCheckToggle, DiagnosticSink, DialectConfig, FeatureDisposition, RefModZeroLengthPolicy,
    SourceMap, SubscriptCheckScope, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, ExceptionCheckMask, HirAdvancing, HirBinOp, HirCondition,
    HirConstValue, HirDataItem, HirDebugContents, HirDebugTraceStmt, HirDeclRef, HirDisplayDevice,
    HirExpr, HirFigurative, HirInitialState, HirInternalCharset, HirM12Arg, HirM12Callee,
    HirM12FunctionCall, HirModule, HirOdoSlideMode, HirParagraph, HirPerformStyle, HirPlace,
    HirProcKind, HirProgram, HirProgramFormatting, HirRecursivity, HirRefMod, HirRelOp,
    HirReturnMode, HirScreenSpecialRegs, HirStmt, HirStorageSection, HirType, JustifiedSpec,
    NumericSignSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_mlir::{CobolMlirContext, lower_hir_to_cobol_mlir};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Silence `unused_crate_dependencies` across crate dependencies.
use coblang_codegen as _;
use coblang_dynload as _;
use coblang_rt as _;
use coblang_rt_core as _;
use llvm_sys as _;
use mlir_sys as _;

/// Builds a dummy [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
fn mk_span(fid: FileId) -> SourceSpan {
    SourceSpan::new(fid, ByteOffset::ZERO, ByteLength::new(4), ExpansionId::ROOT)
}

/// Compiles `src` in `format` with `dcfg` through `coblang-pp`, `coblang-syntax`, `coblang-sema`, and `coblang-mlir`.
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `format` - [`SourceFormat`] (`Free` or `Fixed`).
/// * `src` - COBOL source text.
/// * `dcfg` - [`DialectConfig`] controlling checks, tracing, dump, and profiling.
fn compile_group_to_mlir(
    file_name: &str,
    format: SourceFormat,
    src: &str,
    dcfg: &DialectConfig,
) -> Result<()> {
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
    let unit = preprocess_source_file(
        file_name,
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink)?;
    let ctx = CobolMlirContext::new();
    let _verified = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    Ok(())
}

/// Constructs an empty baseline [`HirProgram`] shell for synthetic MLIR lowering tests.
///
/// # Arguments
///
/// * `name` - Program [`SymbolId`].
/// * `formatting` - [`HirProgramFormatting`] configuration.
/// * `perform_style` - [`HirPerformStyle`] (`IsoStack` or `OsVsContinuation`).
/// * `data_items` - Program [`HirDataItem`] table.
/// * `sp` - Source span.
fn empty_hir_program(
    name: SymbolId,
    formatting: HirProgramFormatting,
    perform_style: HirPerformStyle,
    data_items: Vec<HirDataItem>,
    sp: SourceSpan,
) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(0),
        scope: ScopeId::new(0),
        name,
        formatting,
        perform_style,
        segment_limit: 50,
        odo_slide: HirOdoSlideMode::FixedOffsets,
        recursivity: HirRecursivity::NonRecursive,
        initial_state: HirInitialState::RetainStorage,
        alphabets: Vec::new(),
        collating_sequence: None,
        custom_classes: Vec::new(),
        switches: Vec::new(),
        files: Vec::new(),
        data_items,
        table_init_values: BTreeMap::new(),
        pic_l_depending: BTreeMap::new(),
        conditions_88: Vec::new(),
        reports: Vec::new(),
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
        span: sp,
    }
}

/// Builds `TRIM` calls over all six [`HirFigurative`] variants.
///
/// # Arguments
///
/// * `ret_ty` - Return [`HirType`].
/// * `loc_sym` - Exception location symbol.
/// * `sp` - Source span.
fn build_figurative_trim_calls(
    ret_ty: &HirType,
    loc_sym: SymbolId,
    sp: SourceSpan,
) -> Vec<HirExpr> {
    [
        HirFigurative::Space,
        HirFigurative::Zero,
        HirFigurative::Quote,
        HirFigurative::HighValue,
        HirFigurative::LowValue,
        HirFigurative::All(vec![b'X']),
    ]
    .into_iter()
    .map(|f| {
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: HirM12Callee::Intrinsic { abi_code: 70 },
            args: vec![HirM12Arg::Expr(HirExpr::Const {
                value: HirConstValue::Figurative(f),
                span: sp,
            })],
            refmod: None,
            return_ty: ret_ty.clone(),
            location_sym: loc_sym,
            span: sp,
        }))
    })
    .collect()
}

/// Constructs a simple `HirM12FunctionCall` expression for synthetic tests.
///
/// # Arguments
///
/// * `callee` - [`HirM12Callee`] target.
/// * `args` - Argument list.
/// * `refmod` - Optional [`HirRefMod`].
/// * `return_ty` - Return [`HirType`].
/// * `loc_sym` - Exception location symbol.
/// * `sp` - Source span.
fn mk_m12_expr(
    callee: HirM12Callee,
    args: Vec<HirM12Arg>,
    refmod: Option<HirRefMod>,
    return_ty: HirType,
    loc_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee,
        args,
        refmod,
        return_ty,
        location_sym: loc_sym,
        span: sp,
    }))
}

/// Constructs synthetic [`HirStmt`] items exercising `lower_m12` UTF-8, figurative, `DISPLAY`, and UDF paths.
///
/// # Arguments
///
/// * `syms` - `[udf_sym, iso_sym, loc_sym]` interned symbols.
/// * `places` - `[odo_pl, dst_pl, utf8_pl]` places.
/// * `sp` - Source span.
#[expect(
    clippy::too_many_lines,
    reason = "Builds a single end-to-end synthetic M12 statement table for MLIR lowering coverage."
)]
fn build_m12_test_stmts(
    syms: [SymbolId; 3],
    places: [HirPlace; 3],
    sp: SourceSpan,
) -> Result<Vec<HirStmt>> {
    let [udf_sym, iso_sym, loc_sym] = syms;
    let [odo_pl, dst_pl, utf8_pl] = places;
    let bin_ty = odo_pl.effective_ty.clone();
    let zoned_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let nat_ty = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let utf8_ty = HirType::Utf8 { byte_len: 8 };
    let udf_callee = HirM12Callee::UserDefined {
        external_name: udf_sym,
    };
    let rm_zero = Some(HirRefMod {
        offset: Box::new(HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: sp,
        }),
        length: None,
    });
    let inner_utf8 = mk_m12_expr(
        HirM12Callee::Intrinsic { abi_code: 70 },
        Vec::new(),
        None,
        utf8_ty,
        loc_sym,
        sp,
    );
    let inner_alpha = mk_m12_expr(
        HirM12Callee::Intrinsic { abi_code: 70 },
        Vec::new(),
        None,
        dst_pl.effective_ty.clone(),
        loc_sym,
        sp,
    );
    let extra_trim = mk_m12_expr(
        HirM12Callee::Intrinsic { abi_code: 70 },
        vec![HirM12Arg::Expr(inner_utf8), HirM12Arg::Expr(inner_alpha)],
        None,
        dst_pl.effective_ty.clone(),
        loc_sym,
        sp,
    );
    let mut out: Vec<HirStmt> = build_figurative_trim_calls(&dst_pl.effective_ty, loc_sym, sp)
        .into_iter()
        .chain([extra_trim])
        .map(|src| HirStmt::Move {
            src,
            dst: dst_pl.clone(),
            span: sp,
        })
        .collect();
    let odo_probe = HirM12Arg::OdoLengthProbe {
        base_bytes: 5,
        odo_place: odo_pl,
        elem_stride: 0,
    };
    let disp_ops = vec![
        mk_m12_expr(
            udf_callee.clone(),
            Vec::new(),
            None,
            bin_ty.clone(),
            loc_sym,
            sp,
        ),
        mk_m12_expr(
            udf_callee.clone(),
            Vec::new(),
            rm_zero,
            nat_ty.clone(),
            loc_sym,
            sp,
        ),
        mk_m12_expr(
            HirM12Callee::Intrinsic { abi_code: 63 },
            vec![odo_probe, HirM12Arg::Keyword(iso_sym)],
            None,
            bin_ty,
            loc_sym,
            sp,
        ),
        mk_m12_expr(
            HirM12Callee::Intrinsic { abi_code: 94 },
            vec![HirM12Arg::Expr(HirExpr::Place(utf8_pl))],
            None,
            nat_ty,
            loc_sym,
            sp,
        ),
    ];
    out.extend([
        HirStmt::Display {
            operands: disp_ops,
            device: HirDisplayDevice::Stdout,
            advancing: HirAdvancing::AdvanceLine,
            span: sp,
        },
        HirStmt::Move {
            src: mk_m12_expr(udf_callee, Vec::new(), None, zoned_ty, loc_sym, sp),
            dst: dst_pl,
            span: sp,
        },
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: None,
            span: sp,
        },
    ]);
    Ok(out)
}

/// Exercises `lower_m12` UTF-8, figurative (`Quote`), `NationalBytes`, `DISPLAY`, and UDF branches.
#[test]
fn lower_m12_utf8_figuratives_display_and_udf_branches() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("m12t.cob"),
        String::from(
            "IDENTIFICATION DIVISION.
",
        ),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M12T")?;
    let udf_sym = interner.intern("MYUDF")?;
    let iso_sym = interner.intern("__ISO2023__")?;
    let loc_sym = interner.intern("M12T; ")?;

    let bin_ty = HirType::BinaryInt {
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        byte_width: 4,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let utf8_ty = HirType::Utf8 { byte_len: 8 };
    let mk_item = |id_num: u32, off: u32, sz: u32, ty: HirType| HirDataItem {
        id: DataItemId::new(id_num),
        scope: ScopeId::new(0),
        name: Some(prog_sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::new(off),
        total_byte_size: sz,
        dimensions: Vec::new(),
        redefines: None,
        initial_value: None,
        span: sp,
    };
    let odo_item = mk_item(0, 0, 4, bin_ty.clone());
    let alpha_item = mk_item(1, 4, 8, alpha_ty.clone());
    let utf8_item = mk_item(2, 12, 8, utf8_ty.clone());
    let mk_pl = |id_num: u32, off: u32, ty: HirType| HirPlace {
        item: DataItemId::new(id_num),
        static_offset: ByteOffset::new(off),
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    };
    let stmts = build_m12_test_stmts(
        [udf_sym, iso_sym, loc_sym],
        [
            mk_pl(0, 0, bin_ty),
            mk_pl(1, 4, alpha_ty),
            mk_pl(2, 12, utf8_ty),
        ],
        sp,
    )?;

    for charset in [HirInternalCharset::Ascii, HirInternalCharset::Ebcdic] {
        let fmt = HirProgramFormatting {
            internal_charset: charset,
            ..HirProgramFormatting::default()
        };
        let mut prog = empty_hir_program(
            prog_sym,
            fmt,
            HirPerformStyle::IsoStack,
            vec![odo_item.clone(), alpha_item.clone(), utf8_item.clone()],
            sp,
        );
        prog.entry_statements.clone_from(&stmts);
        let mut bad_child = prog.clone();
        bad_child.id = ProgramUnitId::new(1);
        bad_child.name = SymbolId::new(99_999);
        bad_child.entry_statements = vec![HirStmt::Return {
            mode: HirReturnMode::ExitProgram,
            code: None,
            span: sp,
        }];
        prog.nested.push(bad_child);

        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _verified = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Builds a [`HirStmt::DebugTrace`] hook for `lower_m13` integration tests.
///
/// # Arguments
///
/// * `line_text` - `line_text` command or line tag.
/// * `name_text` - `name_text` payload.
/// * `contents` - [`HirDebugContents`] payload.
/// * `span` - [`SourceSpan`] location.
fn mk_dbg(
    line_text: &str,
    name_text: &str,
    contents: HirDebugContents,
    span: SourceSpan,
) -> HirStmt {
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: HirDeclRef {
            owner_unit: ProgramUnitId::new(0),
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
        },
        line_text: String::from(line_text),
        name_text: String::from(name_text),
        subscripts: Vec::new(),
        contents,
        span,
    }))
}

/// Builds the synthetic `__M13_RT__:*` hook statement list for `lower_m13` integration tests.
///
/// # Arguments
///
/// * `pl` - Scratch [`HirPlace`].
/// * `spans` - `[rdy, rst, cnt, mov, ntr, rdy_now, rst_now]` spans.
#[expect(
    clippy::too_many_lines,
    reason = "Enumerates every `__M13_RT__:*` hook variant in one deterministic fixture vector."
)]
fn build_m13_hook_stmts(pl: &HirPlace, spans: [SourceSpan; 7]) -> Vec<HirStmt> {
    let [
        sp_rdy,
        sp_rst,
        sp_cnt,
        sp_mov,
        sp_ntr,
        sp_rdy_now,
        sp_rst_now,
    ] = spans;
    vec![
        mk_dbg(
            "G:0",
            "M13H",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg("10", "M13H", HirDebugContents::Spaces, sp_rdy),
        mk_dbg(
            "__M13_RT__:IMP_GOBACK",
            "PROCEDURE DIVISION",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SEC_EXIT:0",
            "SEC-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SEC_EXIT:99",
            "SEC-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SEC_EXIT:bad",
            "SEC-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:UNKNOWN_CMD",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SYNC_IO:OPEN",
            "PAR-A	F1",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SYNC_IO:READ",
            "F1",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:SYNC_IO:CLOSE",
            "F1",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:NOTE_EC:15:DIVIDE",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:NOTE_EC:15",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:NOTE_EC:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:FLUSH",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ALT_FT",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:0",
            "		",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:REG:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:0",
            "		",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:4:ALT",
            "	CALLEE	",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:ENTER:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:LEAVE:0:1",
            "		",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:LEAVE:4",
            "	CALLEE	",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:LEAVE:bad:0",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:PROF:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:TOGGLE:2",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:TOGGLE:bad",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:2",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:bad",
            "PAR-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:EV:2",
            "SUPPRESSED",
            HirDebugContents::Spaces,
            sp_ntr,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rst,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_rst,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_cnt,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:0",
            "",
            HirDebugContents::Spaces,
            sp_cnt,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_mov,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rdy_now,
        ),
        mk_dbg(
            "__M13_RT__:TRACE:CONT:1",
            "",
            HirDebugContents::Spaces,
            sp_rst_now,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:ENTER:1",
            "	Jan 01",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:ENTER:0",
            "	Jan 01",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:LOC",
            "PAR-A	MOVE",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:LEAVE",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:VAR:1:1:0",
            "WS-A",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:VAR:bad",
            "WS-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:DUMP:OTHER",
            "",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:MEM:INIT",
            "WS-A",
            HirDebugContents::PlaceValue(pl.clone()),
            sp_rdy,
        ),
        mk_dbg(
            "__M13_RT__:MEM:INIT",
            "WS-A",
            HirDebugContents::Spaces,
            sp_rdy,
        ),
        mk_dbg("__M13_RT__:MEM:CHECK", "", HirDebugContents::Spaces, sp_rdy),
        mk_dbg("__M13_RT__:MEM:OTHER", "", HirDebugContents::Spaces, sp_rdy),
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: None,
            span: sp_rdy,
        },
    ]
}

/// Exercises all `__M13_RT__:*` runtime control hooks and `$SET`/`$set`/`$Set` directives in `lower_m13`.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Single end-to-end integration test exercising all M13 control hooks and `$SET` trace directives."
)]
fn lower_m13_all_rt_control_hooks_and_trace_directives() -> Result<()> {
    let src_text = "      $SET FOO TRACE\n      $set trace\n      $Set trace\n      *c\n       READY TRACE.\n       RESET TRACE.\n       CONTINUE.\n       MOVE A TO B.\n       READY NOW.\n       RESET NOW.\n      $SET NOTRACE\n       CONTINUE.\n";
    let mut sm = SourceMap::new();
    let fid = sm.add_file(String::from("dir/m13h.cob"), String::from(src_text))?;
    let span_at = |needle: &str| {
        let off = u32::try_from(src_text.find(needle).unwrap_or(0)).unwrap_or(0);
        SourceSpan::new(
            fid,
            ByteOffset::new(off),
            ByteLength::new(8),
            ExpansionId::ROOT,
        )
    };
    let ntr_off = u32::try_from(src_text.rfind("CONTINUE").unwrap_or(0)).unwrap_or(0);
    let sp_ntr = SourceSpan::new(
        fid,
        ByteOffset::new(ntr_off),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    let sp_rdy = span_at("READY TRACE");

    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("M13H")?;
    let par_sym = interner.intern("PAR-A")?;
    let alpha_ty = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let item = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: Some(prog_sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: alpha_ty.clone(),
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 8,
        dimensions: Vec::new(),
        redefines: None,
        initial_value: None,
        span: sp_rdy,
    };
    let pl = HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: alpha_ty,
        check_mask: ExceptionCheckMask::NONE,
        span: sp_rdy,
    };
    let hooks = build_m13_hook_stmts(
        &pl,
        [
            sp_rdy,
            span_at("RESET TRACE"),
            span_at("CONTINUE"),
            span_at("MOVE A"),
            sp_ntr,
            span_at("READY NOW"),
            span_at("RESET NOW"),
        ],
    );

    for (style, name_sym, empty_procs) in [
        (HirPerformStyle::IsoStack, prog_sym, false),
        (
            HirPerformStyle::OsVsContinuation,
            SymbolId::new(88_888),
            false,
        ),
        (HirPerformStyle::IsoStack, prog_sym, true),
    ] {
        let mut prog = empty_hir_program(
            name_sym,
            HirProgramFormatting::default(),
            style,
            vec![item.clone()],
            sp_rdy,
        );
        if empty_procs {
            prog.entry_statements.clone_from(&hooks);
        } else {
            prog.procedures = vec![HirParagraph {
                id: ProcedureId::new(0),
                name: par_sym,
                kind: HirProcKind::Paragraph,
                segment_priority: 0,
                section_end: ProcedureId::new(0),
                statements: hooks.clone(),
                span: sp_rdy,
            }];
        }
        let hir_mod = ResolvedHirModule(HirModule {
            programs: vec![prog],
            ..HirModule::default()
        });
        let ctx = CobolMlirContext::new();
        let _verified = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    }
    Ok(())
}

/// Exercises `m09a_verbs` `EXHIBIT` (`PIC S9(9) COMP` signed zoned coercion), `m8_flow` `traceall`, and `m9_tables` `SEARCH`.
#[test]
fn sema_exhibit_traceall_search_perform_evaluate_and_bounds() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.subscript_scope = SubscriptCheckScope::MaxStatic;
    cfg.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.ref_mod_zero_length = RefModZeroLengthPolicy::Allowed;
    cfg.feature_rules
        .insert(String::from("traceall"), FeatureDisposition::Ok);
    cfg.feature_rules
        .insert(String::from("section-exit-check"), FeatureDisposition::Ok);
    cfg.feature_rules.insert(
        String::from("implicit-goback-check"),
        FeatureDisposition::Ok,
    );

    let src = "
>>TURN EC-BOUNDS CHECKING ON
>>TURN REF-MOD-ZERO-LENGTH CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. TRCALL1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-I9     PIC S9(9) COMP VALUE -42.
01 WS-I6     PIC S9(6) COMP VALUE 12.
01 WS-I9S    PIC S9(5)V9(4) COMP VALUE 1.
01 WS-I4     PIC S9(4) COMP VALUE 7.
01 WS-I9V    PIC S9(9)V9 COMP VALUE 3.
01 WS-U9     PIC 9(9) COMP VALUE 5.
01 WS-X      PIC X(6) VALUE 'ABCDEF'.
01 WS-CNT    PIC 9(2) VALUE 1.
01 WS-TBL.
   05 WS-ROW OCCURS 4 TIMES ASCENDING KEY IS WS-KEY INDEXED BY IDX-A.
      10 WS-KEY PIC X(2).
PROCEDURE DIVISION.
MAIN-SEC SECTION.
MAIN-PAR.
    READY TRACE.
    EXHIBIT NAMED WS-I9 WS-I6 WS-I9S WS-I4 WS-I9V WS-U9 WS-X 'LIT'.
    EXHIBIT CHANGED NAMED WS-I9 WS-X.
    EXHIBIT CHANGED WS-I4.
    SET IDX-A TO 1.
    SEARCH WS-ROW VARYING WS-CNT
        AT END MOVE 2 TO WS-CNT
        WHEN WS-KEY(IDX-A) = 'AA' MOVE 3 TO WS-CNT
    END-SEARCH.
    SEARCH WS-ROW
        WHEN WS-KEY(IDX-A) = 'BB' CONTINUE
    END-SEARCH.
    SEARCH ALL WS-ROW
        AT END CONTINUE
        WHEN WS-KEY(IDX-A) = 'CC' MOVE 4 TO WS-CNT
    END-SEARCH.
    PERFORM SUB-PAR.
    PERFORM SUB-PAR 2 TIMES.
    PERFORM SUB-PAR UNTIL WS-CNT > 5.
    PERFORM VARYING WS-CNT FROM 1 BY 1 UNTIL WS-CNT > 2
        MOVE WS-CNT TO WS-U9
    END-PERFORM.
    IF WS-CNT = 99
        PERFORM UNTIL 0 = 1
            EXIT PERFORM
        END-PERFORM
    END-IF.
    EVALUATE WS-CNT
        WHEN 1 MOVE 10 TO WS-U9
        WHEN 2 THRU 4 MOVE 20 TO WS-U9
        WHEN OTHER MOVE 30 TO WS-U9
    END-EVALUATE.
    RESET TRACE.
    STOP RUN.
SUB-PAR.
    ADD 1 TO WS-CNT.
";
    compile_group_to_mlir("trcall1.cob", SourceFormat::Free, src, &cfg)
}

/// Exercises `m13_exceptions` `-fprof`, `-fdump`, `-fmemory-check`, and `EC-SIZE-*` hoisting across divisions.
#[test]
fn sema_prof_fdump_memcheck_and_ec_size_hoisting() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.bounds_checks.subscript = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.odo = BoundCheckToggle::EnabledFatal;
    cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    for key in [
        "prof",
        "fdump",
        "memory-check",
        "stack-check",
        "ec-size-overflow",
        "ec-size-truncation",
        "ec-size-zero-divide",
        "ec-size-exponentiation",
    ] {
        cfg.feature_rules
            .insert(String::from(key), FeatureDisposition::Ok);
    }

    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PROFDMP1 IS RECURSIVE.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A        PIC S9(4) VALUE 10.
01 WS-B        PIC S9(4) VALUE 2.
01 WS-N        PIC 9(2) VALUE 2.
01 WS-STR      PIC X(10) VALUE 'ABCDEFGHIJ'.
01 WS-REDEF REDEFINES WS-STR PIC X(10).
01 WS-GRP.
   05 WS-ELEM  PIC X(4) OCCURS 1 TO 4 TIMES DEPENDING ON WS-N.
01 WS-BASED    PIC X(8) BASED.
LOCAL-STORAGE SECTION.
01 LS-V        PIC S9(4) VALUE 3.
LINKAGE SECTION.
01 LK-ARG      PIC X(4).
PROCEDURE DIVISION.
SEC-ONE SECTION.
PAR-ONE.
    IF (WS-A / WS-B) > 1 AND (WS-A ** 2) > 5
        MOVE WS-STR(WS-A / 5 : WS-B ** 1) TO WS-ELEM(WS-B / 1)
    END-IF.
    EVALUATE WS-A / WS-B
        WHEN 5 PERFORM SEC-TWO
        WHEN OTHER CONTINUE
    END-EVALUATE.
    CALL 'EXTSUB' USING WS-A.
    GOBACK.
ENTRY 'ALTENT1' USING LK-ARG.
SEC-TWO SECTION.
PAR-TWO.
    MOVE LS-V TO WS-A.
PAR-THREE.
    EXIT SECTION.
END PROGRAM PROFDMP1.
";
    compile_group_to_mlir("profdmp1.cob", SourceFormat::Free, src, &cfg)
}

/// Exercises `opt_fastpath` `fast_expr_has_div` rejection branches via `IF` integer comparisons.
#[test]
fn opt_fastpath_div_cmp_branches_via_hir() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("fp.cob"),
        String::from("IDENTIFICATION DIVISION.\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("FPT")?;
    let int_ty = HirType::BinaryInt {
        digits: DigitCount::try_new(9)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        byte_width: 4,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let int_item = HirDataItem {
        id: DataItemId::new(0),
        scope: ScopeId::new(0),
        name: Some(prog_sym),
        level: LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty: int_ty.clone(),
        byte_offset: ByteOffset::ZERO,
        total_byte_size: 4,
        dimensions: Vec::new(),
        redefines: None,
        initial_value: None,
        span: sp,
    };
    let leaf = HirExpr::Place(HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: int_ty,
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    });
    let div_e = HirExpr::Binary {
        op: HirBinOp::Div,
        lhs: Box::new(leaf.clone()),
        rhs: Box::new(leaf.clone()),
        span: sp,
    };
    let mk_if = |lhs: HirExpr, rhs: HirExpr| HirStmt::If {
        cond: HirCondition::Compare {
            op: HirRelOp::Eq,
            lhs,
            rhs,
        },
        then_body: Vec::new(),
        else_body: Vec::new(),
        span: sp,
    };
    let mut prog = empty_hir_program(
        prog_sym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        vec![int_item],
        sp,
    );
    prog.entry_statements = vec![
        mk_if(HirExpr::Neg(Box::new(div_e.clone())), leaf.clone()),
        mk_if(
            HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(leaf.clone()),
                rhs: Box::new(div_e.clone()),
                span: sp,
            },
            leaf.clone(),
        ),
        mk_if(
            HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(div_e.clone()),
                rhs: Box::new(leaf.clone()),
                span: sp,
            },
            leaf.clone(),
        ),
        mk_if(leaf, div_e),
        HirStmt::Return {
            mode: HirReturnMode::StopRun,
            code: None,
            span: sp,
        },
    ];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _verified = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Exercises `opt_fastpath` `try_classify_fast_move` when `src_root` is absent (`None`).
#[test]
fn opt_fastpath_missing_root_move_via_hir() -> Result<()> {
    let mut sm = SourceMap::new();
    let fid = sm.add_file(
        String::from("fpm.cob"),
        String::from("IDENTIFICATION DIVISION.\n"),
    )?;
    let sp = mk_span(fid);
    let mut interner = SymbolInterner::new();
    let prog_sym = interner.intern("FPM")?;
    let ctx = CobolMlirContext::new();

    let alpha_ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let mut bad_move_prog = empty_hir_program(
        prog_sym,
        HirProgramFormatting::default(),
        HirPerformStyle::IsoStack,
        vec![HirDataItem {
            id: DataItemId::new(0),
            scope: ScopeId::new(0),
            name: Some(prog_sym),
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: HirStorageSection::WorkingStorage,
            ty: alpha_ty.clone(),
            byte_offset: ByteOffset::ZERO,
            total_byte_size: 4,
            dimensions: Vec::new(),
            redefines: None,
            initial_value: None,
            span: sp,
        }],
        sp,
    );
    bad_move_prog.entry_statements = vec![HirStmt::Move {
        src: HirExpr::Place(HirPlace {
            item: DataItemId::new(999),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: alpha_ty.clone(),
            check_mask: ExceptionCheckMask::NONE,
            span: sp,
        }),
        dst: HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: alpha_ty,
            check_mask: ExceptionCheckMask::NONE,
            span: sp,
        },
        span: sp,
    }];
    let bad_mod = ResolvedHirModule(HirModule {
        programs: vec![bad_move_prog],
        ..HirModule::default()
    });
    let _ = lower_hir_to_cobol_mlir(&ctx, &bad_mod, &sm, &interner);
    Ok(())
}
