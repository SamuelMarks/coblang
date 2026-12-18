//! Stage 11K subsystem MLIR lowering coverage and conformance audit suite across
//! `lower_m10.rs`–`lower_m20.rs` (`FH--FCD`/`FH--KEYDEF` pointer lowering, per-key collation
//! wire encoding, `-fprof` implicit-fallthrough epilogues, `-ftraceall` conditional-branch
//! deduplication boundaries, `M11` ODO/`LOCAL-STORAGE` indices, and `M12` `TRIM` fast-paths).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileConnectorId, FileId,
    LevelNumber, OptimizationLevel, ProcedureId, ProgramUnitId, Result, ScaleFactor, ScopeId,
    SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, FeatureDisposition, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, ExceptionCheckMask, HirAdvancing, HirAltKeySpec,
    HirCallArg, HirCallReturning, HirCallSpec, HirConstValue, HirDataItem, HirDebugContents,
    HirDebugTraceStmt, HirDecimalSign, HirDeclRef, HirDisplayDevice, HirDuplicateKeyPolicy,
    HirExpr, HirFileFormatOverride, HirInitialState, HirKeyCollationOverride, HirKeySegment,
    HirM12Arg, HirM12Callee, HirM12FunctionCall, HirModule, HirOccursDim, HirOdoSlideMode,
    HirPerformStyle, HirPlace, HirPointerTarget, HirPointerValue, HirProgram, HirProgramFormatting,
    HirRecursivity, HirRefMod, HirScreenSpecialRegs, HirSetPointerSpec, HirStmt, HirStorageSection,
    HirType, JustifiedSpec, ResolvedHirModule, Signedness, TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_mlir::{
    CobolMlirContext, MainEntryMode, lower_cobol_to_llvm_mlir, lower_hir_to_cobol_mlir,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Builds a synthetic [`SourceSpan`] inside `fid`.
///
/// # Arguments
///
/// * `fid` - Owning [`FileId`].
/// * `off` - Byte offset.
/// * `len` - Byte length.
const fn mk_span_at(fid: FileId, off: u32, len: u32) -> SourceSpan {
    SourceSpan::new(
        fid,
        ByteOffset::new(off),
        ByteLength::new(len),
        ExpansionId::ROOT,
    )
}

/// Builds a dummy [`HirDeclRef`] for synthetic `DebugTrace` hooks.
const fn mk_decl_ref() -> HirDeclRef {
    HirDeclRef {
        owner_unit: ProgramUnitId::new(0),
        proc_start: ProcedureId::new(0),
        proc_end: ProcedureId::new(0),
    }
}

/// Builds a minimal [`HirProgram`] shell.
///
/// # Arguments
///
/// * `name` - Program [`SymbolId`].
/// * `formatting` - [`HirProgramFormatting`] settings.
/// * `data_items` - [`HirDataItem`] vector.
/// * `sp` - Source span.
fn mk_prog(
    name: SymbolId,
    formatting: HirProgramFormatting,
    data_items: Vec<HirDataItem>,
    sp: SourceSpan,
) -> HirProgram {
    HirProgram {
        id: ProgramUnitId::new(0),
        scope: ScopeId::new(0),
        name,
        formatting,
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
        data_items,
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
        span: sp,
    }
}

/// Builds a `WorkingStorage` [`HirDataItem`].
///
/// # Arguments
///
/// * `id_num` - Numeric item ID.
/// * `name` - Optional symbol.
/// * `off` - Byte offset.
/// * `sz` - Byte size.
/// * `ty` - [`HirType`].
/// * `sp` - Source span.
const fn mk_item(
    id_num: u32,
    name: Option<SymbolId>,
    off: u32,
    sz: u32,
    ty: HirType,
    sp: SourceSpan,
) -> HirDataItem {
    HirDataItem {
        id: DataItemId::new(id_num),
        scope: ScopeId::new(0),
        name,
        level: LevelNumber::Hierarchy(1),
        parent: None,
        children: Vec::new(),
        section: HirStorageSection::WorkingStorage,
        ty,
        byte_offset: ByteOffset::new(off),
        total_byte_size: sz,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span: sp,
    }
}

/// Builds an unsubscripted [`HirPlace`].
///
/// # Arguments
///
/// * `id_num` - Target item ID.
/// * `off` - Static byte offset.
/// * `ty` - Effective [`HirType`].
/// * `sp` - Source span.
const fn mk_pl(id_num: u32, off: u32, ty: HirType, sp: SourceSpan) -> HirPlace {
    HirPlace {
        item: DataItemId::new(id_num),
        static_offset: ByteOffset::new(off),
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty,
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    }
}

/// Compiles free-format COBOL source with custom `feature_rules` into `(SourceMap, SymbolInterner, ResolvedHirModule)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `features` - Feature keys enabled as [`FeatureDisposition::Ok`] on [`DialectConfig`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if preprocessing, parsing, or semantic lowering fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_cobol_hir_with_features(
    src: &str,
    features: &[coblang_diag::FeatureRuleKey],
) -> Result<(SourceMap, SymbolInterner, ResolvedHirModule)> {
    let mut dialect = DialectConfig::for_dialect(Dialect::Gnu);
    for &feat in features {
        let _ignored = dialect.feature_rules.insert(feat, FeatureDisposition::Ok);
    }
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
    let unit =
        preprocess_source_file("s11k.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let group = parse_preprocessed_unit(&unit, &dialect, &mut interner, &mut sink)?;
    let hir = lower_compilation_group(&group, &dialect, &mut interner, &mut sink)?;
    assert_eq!(
        sink.error_count(),
        0,
        "unexpected frontend errors: {:?}",
        sink.diagnostics()
    );
    Ok((sm, interner, hir))
}

/// Verifies that `-ftraceall` statement trace deduplication resets across conditional arms.
///
/// Covers `lower_m10`, `lower_m11`, `lower_m14`, `lower_m16`, `lower_m19`, and `lower_m20`
/// when mutually exclusive arms execute identical verbs on a single source line.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if compilation or MLIR/LLVM lowering fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11k_traceall_dedup_resets_across_subsystem_cond_branches() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. S11KTRC.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-SEQ ASSIGN TO 's11k_seq.dat'
        ORGANIZATION IS SEQUENTIAL
        FILE STATUS IS WS-FS.
    SELECT F-SD ASSIGN TO 's11k_sd.tmp'.
DATA DIVISION.
FILE SECTION.
FD F-SEQ.
01 F-REC PIC X(4).
SD F-SD.
01 SD-REC.
   05 SD-KEY PIC X(4).
WORKING-STORAGE SECTION.
01 WS-FS PIC XX.
01 WS-FLG PIC X.
   88 WS-OK VALUE 'Y'.
01 WS-A PIC X(4) VALUE 'ABCD'.
01 WS-B PIC X(2).
01 WS-X PIC X(64).
01 WS-GRP.
   05 WS-ITEM PIC X(4) VALUE 'DATA'.
PROCEDURE DIVISION.
MAIN-P.
    STRING WS-A DELIMITED BY SIZE INTO WS-B ON OVERFLOW SET WS-OK TO TRUE NOT ON OVERFLOW SET WS-OK TO TRUE END-STRING.
    UNSTRING WS-A DELIMITED BY SPACE INTO WS-B ON OVERFLOW SET WS-OK TO TRUE NOT ON OVERFLOW SET WS-OK TO TRUE END-UNSTRING.
    ACCEPT WS-A FROM ENVIRONMENT 'S11K_MISSING_ENV' ON EXCEPTION SET WS-OK TO TRUE NOT ON EXCEPTION SET WS-OK TO TRUE END-ACCEPT.
    CALL 'S11K_NO_SUCH_SUB' ON EXCEPTION SET WS-OK TO TRUE NOT ON EXCEPTION SET WS-OK TO TRUE END-CALL.
    DELETE FILE F-SEQ ON EXCEPTION SET WS-OK TO TRUE NOT ON EXCEPTION SET WS-OK TO TRUE END-DELETE.
    READ F-SEQ AT END SET WS-OK TO TRUE NOT AT END SET WS-OK TO TRUE END-READ.
    DISPLAY WS-A AT 0101 ON EXCEPTION SET WS-OK TO TRUE NOT ON EXCEPTION SET WS-OK TO TRUE END-DISPLAY.
    XML GENERATE WS-X FROM WS-GRP ON EXCEPTION SET WS-OK TO TRUE NOT ON EXCEPTION SET WS-OK TO TRUE END-XML.
    SORT F-SD ON ASCENDING KEY SD-KEY INPUT PROCEDURE IS IN-P OUTPUT PROCEDURE IS OUT-P.
    STOP RUN.
IN-P.
    CONTINUE.
OUT-P.
    RETURN F-SD AT END SET WS-OK TO TRUE NOT AT END SET WS-OK TO TRUE END-RETURN.
";
    let (sm, interner, hir) =
        compile_cobol_hir_with_features(src, &[coblang_diag::FeatureRuleKey::Traceall])?;
    let ctx = CobolMlirContext::new();
    let cobol_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_mod = lower_cobol_to_llvm_mlir(
        &ctx,
        &cobol_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?;
    let llvm_txt = llvm_mod.to_mlir_text();

    let trace_ev_calls = llvm_txt
        .matches("llvm.call @coblang_rt_m13_debug_prepare")
        .count();
    assert!(
        trace_ev_calls >= 27,
        "expected outer verb + all 18 sibling-arm SET trace hooks (>= 27), got {trace_ev_calls}"
    );
    Ok(())
}

/// Free-format COBOL fixture exercising `INDEXED` file keys, `ALPHABET`, and `USAGE POINTER` targets.
const S11KFCD_COBOL_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. S11KFCD.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET REV-ALPHA IS 'ZYXWVUTSRQPONMLKJIHGFEDCBA'.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IDX ASSIGN TO 's11k_fcd.idx'
        ORGANIZATION IS INDEXED
        ACCESS MODE IS DYNAMIC
        RECORD KEY IS K-ALP
        FILE STATUS IS WS-FS.
DATA DIVISION.
FILE SECTION.
FD F-IDX.
01 IDX-REC.
   05 K-ALP PIC X(4).
   05 K-UBIN PIC 9(4) COMP-5.
   05 K-SLE PIC S9(4) COMP-5.
   05 K-SBE PIC S9(4) COMP-4.
WORKING-STORAGE SECTION.
01 WS-FS PIC XX.
01 WS-PTR USAGE POINTER.
PROCEDURE DIVISION.
    OPEN OUTPUT F-IDX.
    CLOSE F-IDX.
    STOP RUN.
";

/// Finds the first [`DataItemId`] in `items` whose [`HirType`] satisfies `pred`.
///
/// # Arguments
///
/// * `items` - Program [`HirDataItem`] slice.
/// * `pred` - Predicate matching the desired [`HirType`].
fn find_item_by_ty(items: &[HirDataItem], pred: fn(&HirType) -> bool) -> DataItemId {
    items
        .iter()
        .find(|it| pred(&it.ty))
        .map_or(DataItemId::new(0), |it| it.id)
}

/// Builds a synthetic 2-byte [`HirAltKeySpec`] for `key_item` with `collating_override`.
///
/// # Arguments
///
/// * `key_item` - Backing [`DataItemId`] for the alternate key.
/// * `collating_override` - Per-key [`HirKeyCollationOverride`].
fn mk_alt_key_spec(
    key_item: DataItemId,
    collating_override: HirKeyCollationOverride,
) -> HirAltKeySpec {
    HirAltKeySpec {
        split_name: None,
        key_items: vec![key_item],
        segments: vec![HirKeySegment {
            offset: 0,
            length: 2,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
        collating_override,
    }
}

/// Injects `GcIsam` per-key collation overrides and `FH--FCD` / `FH--KEYDEF` `SetPointer` statements into `prog`.
///
/// # Arguments
///
/// * `prog` - Target [`HirProgram`] to mutate.
fn configure_s11k_fcd_program(prog: &mut HirProgram) {
    let sp = prog.span;
    let ptr_id = find_item_by_ty(&prog.data_items, |ty| matches!(ty, HirType::Pointer));
    let ptr_off = prog
        .data_items
        .get(ptr_id.as_u32() as usize)
        .map_or(0, |it| it.byte_offset.as_u32());
    let ptr_pl = mk_pl(ptr_id.as_u32(), ptr_off, HirType::Pointer, sp);

    let ubin_id = find_item_by_ty(&prog.data_items, |ty| {
        matches!(
            ty,
            HirType::BinaryInt {
                sign: Signedness::Unsigned,
                ..
            }
        )
    });
    let signed_native_id = find_item_by_ty(&prog.data_items, |ty| {
        matches!(
            ty,
            HirType::BinaryInt {
                sign: Signedness::Signed,
                endian: BinaryEndianness::Native,
                ..
            }
        )
    });
    let signed_big_id = find_item_by_ty(&prog.data_items, |ty| {
        matches!(
            ty,
            HirType::BinaryInt {
                sign: Signedness::Signed,
                endian: BinaryEndianness::BigEndian,
                ..
            }
        )
    });
    let alp_id = find_item_by_ty(&prog.data_items, |ty| {
        matches!(ty, HirType::Alphanumeric { byte_len: 4, .. })
    });

    if let Some(fc) = prog.files.first_mut() {
        fc.file_format_override = HirFileFormatOverride::GcIsam;
        fc.collating_alphabet = Some(0);
        fc.primary_collating_override = HirKeyCollationOverride::InheritFile;
        fc.alternate_keys = vec![
            mk_alt_key_spec(ubin_id, HirKeyCollationOverride::InheritFile),
            mk_alt_key_spec(signed_native_id, HirKeyCollationOverride::InheritFile),
            mk_alt_key_spec(signed_big_id, HirKeyCollationOverride::InheritFile),
            mk_alt_key_spec(alp_id, HirKeyCollationOverride::NativeAscii),
            mk_alt_key_spec(alp_id, HirKeyCollationOverride::Ebcdic),
            mk_alt_key_spec(alp_id, HirKeyCollationOverride::Alphabet(0)),
            mk_alt_key_spec(alp_id, HirKeyCollationOverride::Alphabet(99)),
        ];
    }

    let mk_set_fh = |val: HirPointerValue| {
        HirStmt::SetPointer(Box::new(HirSetPointerSpec {
            targets: vec![HirPointerTarget::PointerPlace(ptr_pl.clone())],
            value: val,
            span: sp,
        }))
    };
    prog.entry_statements.insert(
        0,
        mk_set_fh(HirPointerValue::FileFhFcd(FileConnectorId::new(0))),
    );
    prog.entry_statements.insert(
        1,
        mk_set_fh(HirPointerValue::FileFhKeydef(FileConnectorId::new(0))),
    );
    prog.entry_statements.insert(
        2,
        mk_set_fh(HirPointerValue::FileFhFcd(FileConnectorId::new(99))),
    );
}

/// Audits `FH--FCD` / `FH--KEYDEF` pointer lowering and per-key `COLLATING SEQUENCE` wire encoding.
///
/// Covers valid and invalid `FileConnectorId` handles as well as `InheritFile` binary/alpha keys,
/// `NativeAscii`, `Ebcdic`, `Alphabet` (valid & out-of-bounds), and `GcIsam`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if compilation or MLIR/LLVM lowering fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11k_fh_fcd_keydef_and_per_key_collation_wire_audit() -> Result<()> {
    let (sm, interner, mut hir) = compile_cobol_hir_with_features(S11KFCD_COBOL_SRC, &[])?;
    if let Some(prog) = hir.0.programs.first_mut() {
        configure_s11k_fcd_program(prog);
    }

    let ctx = CobolMlirContext::new();
    let cobol_mod = lower_hir_to_cobol_mlir(&ctx, &hir, &sm, &interner)?;
    let llvm_txt = lower_cobol_to_llvm_mlir(
        &ctx,
        &cobol_mod,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?
    .to_mlir_text();
    assert!(llvm_txt.contains("llvm.call @coblang_rt_file_fh_fcd_ptr"));
    assert!(llvm_txt.contains("llvm.call @coblang_rt_file_fh_keydef_ptr"));
    Ok(())
}

/// Builds a synthetic [`HirStmt::DebugTrace`] hook with [`HirDebugContents::Spaces`].
///
/// # Arguments
///
/// * `txt` - Runtime debug command line (`__M13_RT__:*`).
/// * `name` - Payload name string.
/// * `span` - Source span.
fn mk_spaces_debug_trace(txt: &str, name: String, span: SourceSpan) -> HirStmt {
    HirStmt::DebugTrace(Box::new(HirDebugTraceStmt {
        section: mk_decl_ref(),
        line_text: String::from(txt),
        name_text: name,
        subscripts: Vec::new(),
        contents: HirDebugContents::Spaces,
        span,
    }))
}

/// Audits `-fprof` implicit-fallthrough epilogues when `__M13_RT__:PROF:*` hooks reside solely inside
/// named `PROCEDURE DIVISION` paragraphs (`lower_m13.rs`).
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if compilation or MLIR/LLVM lowering fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn stage11k_fprof_implicit_fallthrough_in_paragraph_only() -> Result<()> {
    let prof_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. S11KPROF.
PROCEDURE DIVISION.
ONLY-PARA.
    DISPLAY 'FALLTHROUGH'.
";
    let (sm_prof, interner_prof, mut hir_prof) = compile_cobol_hir_with_features(prof_src, &[])?;
    let tab = char::from(9_u8);
    if let Some(prog) = hir_prof.0.programs.first_mut() {
        prog.entry_statements.clear();
        let sp = prog.span;
        if let Some(para) = prog.procedures.first_mut() {
            para.statements.insert(
                0,
                mk_spaces_debug_trace(
                    "__M13_RT__:PROF:ENTER:0",
                    format!("s11k.cob{tab}S11KPROF{tab}S11KPROF"),
                    sp,
                ),
            );
        }
    }
    let ctx = CobolMlirContext::new();
    let prof_cobol = lower_hir_to_cobol_mlir(&ctx, &hir_prof, &sm_prof, &interner_prof)?;
    let prof_llvm = lower_cobol_to_llvm_mlir(
        &ctx,
        &prof_cobol,
        OptimizationLevel::O0,
        MainEntryMode::EmitMain,
    )?
    .to_mlir_text();
    assert!(
        prof_llvm
            .matches("llvm.call @coblang_rt_m13_debug_prepare")
            .count()
            >= 2,
        "expected both paragraph PROF:ENTER and implicit fallthrough PROF:LEAVE hooks"
    );
    Ok(())
}

/// Covers `preserve_quoted_entry_prof_payload`, `EV_CUR`, `MOD_ENTRY_DECL`, and `AT END` clause
/// line resolution in `lower_m13.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if source-map registration or MLIR lowering fails.
#[test]
fn stage11k_m13_prof_entry_and_trace_span_edges() -> Result<()> {
    let tab = char::from(9_u8);
    let nl = char::from(10_u8);
    let ctx = CobolMlirContext::new();

    let mut sm = SourceMap::new();
    let file_dbl = sm.add_file(
        String::from("edq.cob"),
        format!("{}{nl}", r#"       ENTRY "MyEnt"."#),
    )?;
    let file_sgl = sm.add_file(
        String::from("esq.cob"),
        format!("       ENTRY 'SqEnt'.{nl}"),
    )?;
    let f_unq = sm.add_file(
        String::from("eunq.cob"),
        format!("{}{nl}", r#"       ENTRY "unterm"#),
    )?;
    let f_eof = sm.add_file(String::from("eof.cob"), format!("a{nl}"))?;
    let f_decl = sm.add_file(
        String::from("decl.cob"),
        format!("       END-IF. END FOO. SEARCH ALL TBL.{nl}       SEARCH TBL END DISPLAY 1{nl}"),
    )?;

    let span_dbl = mk_span_at(file_dbl, 7, 10);
    let span_sgl = mk_span_at(file_sgl, 7, 10);
    let sp_unq = mk_span_at(f_unq, 7, 10);
    let sp_eof = mk_span_at(f_eof, 2, 0);
    let sp_decl = mk_span_at(f_decl, 0, 39);
    let sp_end_only = mk_span_at(f_decl, 40, 31);

    let mut interner = SymbolInterner::new();
    let psym = interner.intern("M13K")?;

    let mut prog = mk_prog(psym, HirProgramFormatting::default(), Vec::new(), span_dbl);
    prog.entry_statements = vec![
        mk_spaces_debug_trace(
            "__M13_RT__:PROF:REG:1",
            format!("S{tab}P{tab}MYENT"),
            span_dbl,
        ),
        mk_spaces_debug_trace(
            "__M13_RT__:PROF:REG:1",
            format!("S{tab}P{tab}SQENT"),
            span_sgl,
        ),
        mk_spaces_debug_trace(
            "__M13_RT__:PROF:REG:1",
            format!("S{tab}P{tab}UNTERM"),
            sp_unq,
        ),
        mk_spaces_debug_trace("__M13_RT__:PROF:REG:1", format!("S{tab}P{tab}EOF"), sp_eof),
        mk_spaces_debug_trace(
            "__M13_RT__:TRACE:EV_CUR:bad",
            String::from("ITEM"),
            span_dbl,
        ),
        mk_spaces_debug_trace(
            "__M13_RT__:TRACE:MOD_ENTRY_DECL",
            String::from("M13K"),
            sp_decl,
        ),
        mk_spaces_debug_trace(
            "__M13_RT__:TRACE:EV:3",
            String::from("AT END"),
            mk_span_at(f_decl, 24, 15),
        ),
        mk_spaces_debug_trace("__M13_RT__:TRACE:EV:3", String::from("AT END"), sp_end_only),
    ];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}

/// Builds the 4 `LOCAL-STORAGE` and `INDEXED BY` data items (IDs `0..=3`) for `lower_m11.rs` coverage.
///
/// # Arguments
///
/// * `sub_sym` - Item [`SymbolId`].
/// * `a4` - 4-byte alphanumeric [`HirType`].
/// * `sp` - Source span.
fn build_s11k_local_index_items(
    sub_sym: SymbolId,
    a4: &HirType,
    sp: SourceSpan,
) -> Vec<HirDataItem> {
    let idx_owned = mk_item(0, Some(sub_sym), 0, 8, HirType::Index, sp);
    let mut ls_tbl = mk_item(1, Some(sub_sym), 0, 8, a4.clone(), sp);
    ls_tbl.section = HirStorageSection::LocalStorage;
    ls_tbl.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: vec![DataItemId::new(0)],
    }];
    let idx_unowned = mk_item(2, Some(sub_sym), 8, 8, HirType::Index, sp);
    let mut ls_plain = mk_item(3, Some(sub_sym), 8, 4, a4.clone(), sp);
    ls_plain.section = HirStorageSection::LocalStorage;
    vec![idx_owned, ls_tbl, idx_unowned, ls_plain]
}

/// Builds the static/dynamic ODO group hierarchy, alphanumeric/national items (IDs `4..=11`),
/// and `[pl_odo_cnt, pl_alp, pl_nat]` places.
///
/// # Arguments
///
/// * `sub_sym` - Item [`SymbolId`].
/// * `sp` - Source span.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if bounded `DigitCount` construction fails.
fn build_s11k_odo_group_items(
    sub_sym: SymbolId,
    sp: SourceSpan,
) -> Result<(Vec<HirDataItem>, [HirPlace; 3])> {
    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let a8 = HirType::Alphanumeric {
        byte_len: 8,
        justified: JustifiedSpec::Left,
    };
    let nat4 = HirType::National {
        char_len: 4,
        justified: JustifiedSpec::Left,
    };
    let g_static = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let bin_u32 = HirType::BinaryInt {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        byte_width: 4,
        sign: Signedness::Unsigned,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };

    let mut grp_st = mk_item(4, Some(sub_sym), 16, 8, g_static.clone(), sp);
    grp_st.children = vec![DataItemId::new(5)];
    let mut ch_st = mk_item(5, Some(sub_sym), 16, 8, g_static.clone(), sp);
    ch_st.level = LevelNumber::Hierarchy(5);
    ch_st.parent = Some(DataItemId::new(4));
    ch_st.children = vec![DataItemId::new(6)];
    ch_st.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: None,
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let mut gch_st = mk_item(6, Some(sub_sym), 16, 4, a4.clone(), sp);
    gch_st.level = LevelNumber::Hierarchy(10);
    gch_st.parent = Some(DataItemId::new(5));

    let mut grp_odo_ch = mk_item(7, Some(sub_sym), 24, 8, g_static, sp);
    grp_odo_ch.children = vec![DataItemId::new(8)];
    let mut ch_odo = mk_item(8, Some(sub_sym), 24, 8, a4, sp);
    ch_odo.level = LevelNumber::Hierarchy(5);
    ch_odo.parent = Some(DataItemId::new(7));
    ch_odo.dimensions = vec![HirOccursDim {
        min: 1,
        max: 2,
        element_byte_stride: 4,
        depending_on: Some(DataItemId::new(9)),
        keys: Vec::new(),
        indexed_by: Vec::new(),
    }];
    let odo_cnt = mk_item(9, Some(sub_sym), 32, 4, bin_u32.clone(), sp);
    let alp_item = mk_item(10, Some(sub_sym), 36, 8, a8.clone(), sp);
    let nat_item = mk_item(11, Some(sub_sym), 44, 8, nat4.clone(), sp);
    let places = [
        mk_pl(9, 32, bin_u32, sp),
        mk_pl(10, 36, a8, sp),
        mk_pl(11, 44, nat4, sp),
    ];

    Ok((
        vec![
            grp_st, ch_st, gch_st, grp_odo_ch, ch_odo, odo_cnt, alp_item, nat_item,
        ],
        places,
    ))
}

/// Builds an `M12Call` `HirExpr` invoking `IntrinsicId::Trim` returning an 8-byte alphanumeric type.
///
/// # Arguments
///
/// * `args` - Intrinsic [`HirM12Arg`] list.
/// * `refmod` - Optional [`HirRefMod`].
/// * `lead_sym` - Location [`SymbolId`].
/// * `sp` - Source span.
fn mk_s11k_trim_call(
    args: Vec<HirM12Arg>,
    refmod: Option<HirRefMod>,
    lead_sym: SymbolId,
    sp: SourceSpan,
) -> HirExpr {
    HirExpr::M12Call(Box::new(HirM12FunctionCall {
        callee: HirM12Callee::Intrinsic {
            abi_code: IntrinsicId::Trim.to_abi_code(),
        },
        args,
        refmod,
        return_ty: HirType::Alphanumeric {
            byte_len: 8,
            justified: JustifiedSpec::Left,
        },
        location_sym: lead_sym,
        span: sp,
    }))
}

/// Builds the `HirStmt::Display` exercising all 5 `IntrinsicId::Trim` fast-path and `OdoLengthProbe` arms.
///
/// # Arguments
///
/// * `syms` - `[lead_sym, trail_sym, both_sym, one_sym]`.
/// * `places` - `[pl_odo_cnt, pl_alp, pl_nat]`.
/// * `sp` - Source span.
fn build_s11k_trim_display_stmt(
    syms: [SymbolId; 4],
    places: [HirPlace; 3],
    sp: SourceSpan,
) -> HirStmt {
    let [lead_sym, trail_sym, both_sym, one_sym] = syms;
    let [pl_odo_cnt, pl_alp, pl_nat] = places;
    let one_e = HirExpr::Const {
        value: HirConstValue::Decimal {
            text: one_sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span: sp,
    };

    HirStmt::Display {
        operands: vec![
            mk_s11k_trim_call(vec![HirM12Arg::RawStoragePlace(pl_nat)], None, lead_sym, sp),
            mk_s11k_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp.clone()),
                    HirM12Arg::Keyword(lead_sym),
                ],
                None,
                lead_sym,
                sp,
            ),
            mk_s11k_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp.clone()),
                    HirM12Arg::Keyword(trail_sym),
                ],
                None,
                lead_sym,
                sp,
            ),
            mk_s11k_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp.clone()),
                    HirM12Arg::Keyword(both_sym),
                ],
                Some(HirRefMod {
                    offset: Box::new(one_e.clone()),
                    length: Some(Box::new(one_e.clone())),
                }),
                lead_sym,
                sp,
            ),
            mk_s11k_trim_call(
                vec![
                    HirM12Arg::RawStoragePlace(pl_alp),
                    HirM12Arg::Expr(one_e),
                    HirM12Arg::OdoLengthProbe {
                        base_bytes: 4,
                        odo_place: pl_odo_cnt,
                        elem_stride: 4,
                    },
                ],
                None,
                lead_sym,
                sp,
            ),
        ],
        device: HirDisplayDevice::Stdout,
        advancing: HirAdvancing::AdvanceLine,
        span: sp,
    }
}

/// Covers `lower_m11.rs` (`LOCAL-STORAGE` `INDEXED BY`, whitespace `PROGRAM-ID`, static vs dynamic
/// ODO `BY CONTENT`/`BY VALUE` `LENGTH OF`), `lower_m12.rs` (`TRIM` fast-path arms), and `lower_m20.rs`.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if HIR construction or MLIR lowering fails.
#[test]
fn stage11k_m11_m12_m20_odo_trim_and_local_index_edges() -> Result<()> {
    let mut sm = SourceMap::new();
    let nl = char::from(10_u8);
    let fid = sm.add_file(String::from("m11k.cob"), format!("a{nl}"))?;
    let sp = mk_span_at(fid, 0, 1);
    let mut interner = SymbolInterner::new();
    let psym = interner.intern("   ")?;
    let sub_sym = interner.intern("SUB")?;
    let lead_sym = interner.intern("LEADING")?;
    let trail_sym = interner.intern("TRAILING")?;
    let both_sym = interner.intern("BOTH")?;
    let one_sym = interner.intern("1")?;

    let a4 = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let g_static = HirType::Group {
        static_byte_len: 8,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let mut items = build_s11k_local_index_items(sub_sym, &a4, sp);
    let (odo_items, trim_places) = build_s11k_odo_group_items(sub_sym, sp)?;
    items.extend(odo_items);

    let pl_grp_st = mk_pl(4, 16, g_static.clone(), sp);
    let pl_grp_odo = mk_pl(7, 24, g_static, sp);

    let mut prog = mk_prog(psym, HirProgramFormatting::default(), items, sp);
    prog.entry_statements = vec![
        HirStmt::Call(Box::new(HirCallSpec {
            callee: HirExpr::Const {
                value: HirConstValue::Bytes(b"sub".to_vec()),
                span: sp,
            },
            args: vec![
                HirCallArg::ByContent(HirExpr::LengthOf(pl_grp_st.clone())),
                HirCallArg::ByContent(HirExpr::LengthOf(pl_grp_odo.clone())),
                HirCallArg::ByValue(HirExpr::LengthOf(pl_grp_st)),
                HirCallArg::ByValue(HirExpr::LengthOf(pl_grp_odo)),
            ],
            returning: HirCallReturning::ImplicitReturnCode,
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        build_s11k_trim_display_stmt([lead_sym, trail_sym, both_sym, one_sym], trim_places, sp),
    ];
    let hir_mod = ResolvedHirModule(HirModule {
        programs: vec![prog],
        ..HirModule::default()
    });
    let ctx = CobolMlirContext::new();
    let _ignored = lower_hir_to_cobol_mlir(&ctx, &hir_mod, &sm, &interner)?;
    Ok(())
}
